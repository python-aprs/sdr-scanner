"""Winlink RMS gateway: AX.25 connections over KISS, relayed to a CMS.

    winlink-gw --call KF7HVM-10 --kiss 127.0.0.1:8001

Each station that connects to the gateway callsign is logged in to the CMS
under its own callsign, then bytes are passed both ways untouched, as the
Linux RMS Gateway does. The gateway's Winlink password comes from the
WINLINK_GW_PASSWORD environment variable (an EnvironmentFile in systemd).

When no CMS can be reached, it answers B2F itself instead (post office
mode, see postoffice.py): mail is kept on the gateway and handed to each
addressed callsign when that station connects. --post-office always does
that for every connection; off hangs up as before.

With --idle-exit, it exits after that many minutes without a connection,
which stops packet mode (see packet-mode).
"""

from __future__ import annotations

import argparse
import asyncio
import logging
import os
import sys
import time

import kiss
from ax253.link import LinkConfig, LinkEndpoint

from . import cms, postoffice

log = logging.getLogger("winlink_gw")

# Give the last bytes this long to be acknowledged before hanging up anyway.
CLOSE_WAIT = 180.0


class Gateway:
    def __init__(self, args: argparse.Namespace, password: str) -> None:
        self.args = args
        self.password = password
        self.gwcall = args.call.upper()
        self.servers = [cms.CmsServer.parse(s) for s in args.cms]
        self.last_activity = time.monotonic()
        self.sessions = 0
        self.store: postoffice.Store | None = None
        if args.post_office != "off":
            os.makedirs(os.path.dirname(os.path.abspath(args.store)), exist_ok=True)
            self.store = postoffice.Store(args.store)
            if n := self.store.expire(args.keep_days):
                log.info("post office: expired %d messages", n)

    def greeting(self) -> bytes:
        text = f"{self.gwcall} - Winlink RMS gateway"
        if self.args.grid:
            text += f" ({self.args.grid})"
        lines = [text]
        if self.args.banner:
            with open(self.args.banner) as f:
                lines += f.read().splitlines()
        return ("\r".join(lines) + "\r\r").encode("latin1", "replace")

    async def serve(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        """One station's session: log it in to the CMS and relay both ways."""
        user = str(writer.get_extra_info("peername"))
        user = user.removesuffix("-0")
        started = time.monotonic()
        self.sessions += 1
        self.last_activity = started
        log.info("%s connected", user)
        writer.write(self.greeting())
        if self.args.post_office == "always":
            await self.post_office(reader, writer, user, started)
            return
        try:
            session = await cms.login(self.servers, user, self.gwcall, self.password)
        except cms.Unreachable as e:
            log.error("%s: no CMS: %s", user, e)
            if self.store is not None:
                writer.write(b"The Winlink CMS can't be reached: this is the post office.\r")
                await self.post_office(reader, writer, user, started)
                return
            writer.write(b"*** Sorry, no connection to the Winlink CMS. Try later.\r")
            await self._hang_up(writer)
            self.sessions -= 1
            return
        except cms.LoginError as e:
            log.error("%s: no CMS login: %s", user, e)
            writer.write(b"*** Sorry, the Winlink CMS refused the login. Try later.\r")
            await self._hang_up(writer)
            self.sessions -= 1
            return
        log.info("%s logged in to CMS", user)
        cms_in = cms_out = 0

        async def cms_to_rf() -> None:
            nonlocal cms_in
            data = session.early
            while data:
                cms_in += len(data)
                writer.write(data)
                self.last_activity = time.monotonic()
                await writer.drain()  # waits while a window's worth is unacknowledged
                data = await session.read()
            log.info("%s: CMS closed the session", user)

        async def rf_to_cms() -> None:
            nonlocal cms_out
            while data := await reader.read(4096):
                cms_out += len(data)
                session.write(data)
                self.last_activity = time.monotonic()
                await session.drain()
            log.info("%s: radio link down", user)

        tasks = [asyncio.ensure_future(cms_to_rf()), asyncio.ensure_future(rf_to_cms())]
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for t in tasks:
                if t.done() and not t.cancelled() and t.exception() is not None:
                    log.warning("%s: relay ended: %r", user, t.exception())
            session.close()
            await self._hang_up(writer)
            for t in tasks:
                t.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            self.sessions -= 1
            self.last_activity = time.monotonic()
            log.info(
                "%s done after %.0f s: %d bytes from CMS, %d to CMS",
                user,
                time.monotonic() - started,
                cms_in,
                cms_out,
            )

    async def post_office(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        user: str,
        started: float,
    ) -> None:
        assert self.store is not None
        try:
            await postoffice.serve(reader, writer, self.store, self.gwcall, user)
        finally:
            await self._hang_up(writer)
            self.sessions -= 1
            self.last_activity = time.monotonic()
            log.info("%s done after %.0f s (post office)", user, time.monotonic() - started)

    async def _hang_up(self, writer: asyncio.StreamWriter) -> None:
        """DISC once everything written is acknowledged, or give up waiting."""
        writer.close()
        try:
            await asyncio.wait_for(writer.wait_closed(), CLOSE_WAIT)
        except (TimeoutError, ConnectionError):
            writer.transport.abort()

    async def watch_idle(self) -> None:
        limit = self.args.idle_exit * 60
        while True:
            await asyncio.sleep(10)
            if self.sessions == 0 and time.monotonic() - self.last_activity > limit:
                log.info("no connections for %d min, exiting", self.args.idle_exit)
                return


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(prog="winlink-gw", description=__doc__.split("\n\n")[0])
    p.add_argument("--call", required=True, help="gateway callsign with SSID, e.g. KF7HVM-10")
    p.add_argument("--kiss", default="127.0.0.1:8001", help="KISS TCP host:port (Dire Wolf)")
    p.add_argument(
        "--cms",
        action="append",
        default=None,
        help="CMS host[:port], repeat for fallbacks (default cms.winlink.org:8772)",
    )
    p.add_argument("--grid", default="", help="grid square for the greeting")
    p.add_argument("--banner", help="file of extra lines for the greeting")
    p.add_argument(
        "--post-office",
        choices=["off", "fallback", "always"],
        default="fallback",
        help="answer B2F locally: when no CMS can be reached (default), always, or never",
    )
    p.add_argument(
        "--store",
        default="/var/lib/winlink-gw/postoffice.sqlite",
        help="post office mail file",
    )
    p.add_argument("--keep-days", type=float, default=30, help="post office mail expiry")
    p.add_argument("--paclen", type=int, default=128, help="bytes per I frame")
    p.add_argument("--window", type=int, default=4, help="I frames outstanding (1-7)")
    p.add_argument("--t1", type=float, default=6.0, help="base retry time, seconds")
    p.add_argument("--retries", type=int, default=10, help="tries before dropping a link")
    p.add_argument("--idle-exit", type=float, default=0, help="exit after this many idle minutes")
    p.add_argument("-v", "--verbose", action="count", default=0)
    args = p.parse_args(argv)
    args.cms = args.cms or ["cms.winlink.org:8772"]
    if not 1 <= args.window <= 7:
        p.error("--window must be 1-7")
    return args


def link_config(args: argparse.Namespace) -> LinkConfig:
    return LinkConfig(n1=args.paclen, k=args.window, t1=args.t1, n2=args.retries)


async def run_kiss(gw: Gateway, host: str, port: int, config: LinkConfig, retry: float = 5.0):
    """Answer calls to the gateway over a KISS TCP port, reconnecting."""
    while True:
        try:
            _, protocol = await kiss.create_tcp_connection(host, port)
        except OSError as e:
            log.warning("KISS %s:%d: %s; retrying in %.0f s", host, port, e, retry)
            await asyncio.sleep(retry)
            continue
        log.info("KISS connected to %s:%d", host, port)
        endpoint = LinkEndpoint(protocol, gw.gwcall, config=config)
        endpoint.serve(gw.serve)
        async for _frame in protocol.read():
            pass  # not for the gateway (UI frames, other stations)
        log.warning("KISS connection lost")
        endpoint.close()
        await asyncio.sleep(retry)


async def amain(args: argparse.Namespace, password: str) -> None:
    gw = Gateway(args, password)
    host, _, port = args.kiss.rpartition(":")
    kiss_task = asyncio.ensure_future(
        run_kiss(gw, host or "127.0.0.1", int(port), link_config(args))
    )
    if args.idle_exit > 0:
        await gw.watch_idle()
        kiss_task.cancel()
    else:
        await kiss_task


def main(argv: list[str] | None = None) -> None:
    args = parse_args(argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose > 1 else logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    if args.verbose:
        logging.getLogger("ax253.link").setLevel(logging.DEBUG)
    password = os.environ.get("WINLINK_GW_PASSWORD", "")
    if not password and args.post_office != "always":
        sys.exit("set WINLINK_GW_PASSWORD to the gateway callsign's Winlink password")
    try:
        asyncio.run(amain(args, password))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
