"""Winlink RMS gateway: AX.25 connections over KISS, relayed to a CMS.

    winlink-gw --call KF7HVM-10 --kiss 127.0.0.1:8001

Each station that connects to the gateway callsign is logged in to the CMS
under its own callsign, then bytes are passed both ways untouched, as the
Linux RMS Gateway does. The gateway's Winlink password comes from the
WINLINK_GW_PASSWORD environment variable (an EnvironmentFile in systemd).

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

from ax253 import Address

from . import cms
from .ax25link import Connection, Link, LinkParams, run_kiss, station

log = logging.getLogger("winlink_gw")

# Stop reading the CMS while this much waits to go over the air.
MAX_PENDING = 8192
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

    def greeting(self) -> bytes:
        text = f"{self.gwcall} - Winlink RMS gateway"
        if self.args.grid:
            text += f" ({self.args.grid})"
        lines = [text]
        if self.args.banner:
            with open(self.args.banner) as f:
                lines += f.read().splitlines()
        return ("\r".join(lines) + "\r\r").encode("latin1", "replace")

    async def serve(self, conn: Connection) -> None:
        user = station(conn.remote)
        started = time.monotonic()
        self.sessions += 1
        self.last_activity = started
        log.info("%s connected", user)
        conn.write(self.greeting())
        try:
            session = await cms.login(self.servers, user, self.gwcall, self.password)
        except cms.LoginError as e:
            log.error("%s: no CMS login: %s", user, e)
            conn.write(b"*** Sorry, no connection to the Winlink CMS. Try later.\r")
            await self._hang_up(conn)
            self.sessions -= 1
            return
        log.info("%s logged in to CMS", user)
        cms_in = cms_out = 0

        async def cms_to_rf() -> None:
            nonlocal cms_in
            data = session.early
            while data:
                cms_in += len(data)
                conn.write(data)
                self.last_activity = time.monotonic()
                while conn.pending > MAX_PENDING and not conn.closed.is_set():
                    await asyncio.sleep(0.5)
                if conn.closed.is_set():
                    return
                data = await session.read()
            log.info("%s: CMS closed the session", user)

        async def rf_to_cms() -> None:
            nonlocal cms_out
            while data := await conn.read():
                cms_out += len(data)
                session.write(data)
                self.last_activity = time.monotonic()
                await session.drain()
            log.info("%s: radio link down", user)

        tasks = [asyncio.ensure_future(cms_to_rf()), asyncio.ensure_future(rf_to_cms())]
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        except Exception:
            log.exception("%s: relay failed", user)
        finally:
            for t in tasks:
                if t.done() and not t.cancelled() and t.exception() is not None:
                    log.error("%s: relay failed", user, exc_info=t.exception())
            session.close()
            await self._hang_up(conn)
            for t in tasks:
                t.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            self.sessions -= 1
            self.last_activity = time.monotonic()
            log.info(
                "%s done after %.0f s: %d bytes from CMS, %d to CMS, %d retries",
                user,
                time.monotonic() - started,
                cms_in,
                cms_out,
                conn.retries,
            )

    async def _hang_up(self, conn: Connection) -> None:
        conn.close()
        try:
            await asyncio.wait_for(conn.closed.wait(), CLOSE_WAIT)
        except TimeoutError:
            conn.abort()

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


async def amain(args: argparse.Namespace, password: str) -> None:
    gw = Gateway(args, password)
    params = LinkParams(paclen=args.paclen, window=args.window, t1_base=args.t1, n2=args.retries)
    link = Link(None, [Address.from_str(gw.gwcall)], gw.serve, params)
    host, _, port = args.kiss.rpartition(":")
    kiss_task = asyncio.ensure_future(run_kiss(host or "127.0.0.1", int(port), link))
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
    if args.verbose < 2:
        logging.getLogger("winlink_gw.ax25link").setLevel(
            logging.DEBUG if args.verbose else logging.INFO
        )
    password = os.environ.get("WINLINK_GW_PASSWORD", "")
    if not password:
        sys.exit("set WINLINK_GW_PASSWORD to the gateway callsign's Winlink password")
    try:
        asyncio.run(amain(args, password))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
