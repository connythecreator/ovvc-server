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
cargo run -p ovvc-server -- serve \
  --listen /ip4/0.0.0.0/tcp/7000 \
  --identity ~/.local/share/ovvc/server-identity.key
```

The server prints its relay peer id and the address to share with clients. Stop
it with Ctrl-C.

## Bundle import

A guild is founded by its human owner and exported as a bundle. The owner seals
the bundle with their founder key, which the server never stores:

```sh
ovvc-server guild seal --bundle <dir> --founder-key <owner-key>
ovvc-server guild create --bundle <dir> --expect-head <event-id>
```

`guild create` verifies the founder's signature over the head, replays the
events, requires the roster and the server's own membership, and refuses a
truncated or rolled-back head. The accepted head is recorded under
`<data-dir>/heads/` so a later import cannot move backwards.

`--expect-head` is required: a fresh data directory has no recorded head, so it
cannot otherwise tell an old but validly signed bundle from the current one.
Take the head from the owner or another member out of band. The import refuses
a bundle whose signed head differs. `guild head` prints that value:

```sh
ovvc-server guild head --bundle <dir>
ovvc-server guild import --guild <id> --bundle <dir> --expect-head <event-id>
```

Imports also refuse a bundle over 4 GiB, a manifest over 1 MiB, a parity shard
over 16 MiB, a non-regular file anywhere in the bundle, and a replay past one
million events or ten minutes.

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

## History

The history starts from the split of `open-voice-video-chat` at commit
`14c69a8` (2026-12-19). The earlier history remains in that repository.

## Licence

GPL-3.0-or-later. See `LICENSE`.
