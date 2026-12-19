Contains a server and relay client for the ovvc swarm.

The server is authoritative over every interaction ovvc handles. It may carry
multiple guilds. Peers direct-connect during calls and message transports, and
the server can act as a relay only, for users who want a peer-to-peer
experience.

Guilds can be migrated from a P2P to a server-backed version, in which all
database shards are taken from each peer and assembled into one complete
database. To help with indexing and recovery, trusted peers may also hold
parity of the database.

## Quick start

```sh
cargo run -p ovvc-server -- \
  --listen /ip4/0.0.0.0/tcp/7000 \
  --identity ~/.local/share/ovvc/server-identity.key
```

The server prints its relay peer id and the address to share with clients. Stop
it with Ctrl-C.

## Layout

- `crates/ovvc-server`: the binary. CLI, signals and wiring.
- `crates/ovvc-server-core`: the library. Relay, guild host and bundle import.

The foundation crates live in the sibling `ovvc-utils` checkout, so clone the
four repositories as siblings:

```
OVVC/
  ovvc/
  ovvc-utils/
  ovvc-server/
  ovvc-sdk/
```

## Licence

GPL-3.0-or-later. See `LICENSE`.
