# A node behind a carrier's NAT

## Tunnel (`with = ["tunnel"]`)

Other AllStarLink nodes connect in on UDP 4569. Where no port can be forwarded,
as behind CGNAT, the node uses a WireGuard tunnel to a host that has a public
address and forwards that port:

- On the node: `wg genkey | sudo tee /etc/wireguard/wg0.key | wg pubkey` (the
  key file `root`, 0600), then fill in `/etc/wireguard/wg0.conf`, which the
  installer only writes once, and `sudo systemctl enable --now wg-quick@wg0`.
- On the public host: a peer for the node, and a DNAT of UDP 4569 to the node's
  tunnel address.

Only Asterisk's user is routed through it, so the node registers with the public
host's address. `wg-nat-kick.timer` moves to a new local port when the tunnel
has had no handshake for 150 seconds: after a change of uplink, the site's NATs
can hold on to a flow that no longer works.

## Fallback uplink (`with = ["uplink-fallback"]`)

NetworkManager checks each uplink against `cp.cloudflare.com` every minute and
prefers one that has internet. The name is pinned in `/etc/hosts`, so that a
dead uplink's DNS can't fail the check on every uplink at once. To undo it,
delete `/etc/NetworkManager/conf.d/90-internet-fallback.conf` and the line in
`/etc/hosts`, then `sudo nmcli general reload`.
