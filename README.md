# MyHood Social Network — backend

**Your community, your node.**

MyHood Social Network is a social network for small communities. Instead of one
big platform, every community — a family, a group of friends, a club, a company,
a trainer — runs its own **node**: a small Rust server that holds its channels,
posts, chat and files. The Flutter app keeps many nodes connected at once and
switches between them; each node keeps its own look and its own rules.

This repository contains the Rust core library, the node server and the
Finance module. The client app is developed separately.

## What the node does

- **Signed records** — every post is signed by its author and stored in an
  append-only log; deletions are also recorded in the log (tombstone, hide,
  erase).
- **Channels** — wall (posts), chat (messages) or mixed.
- **Accounts and devices** — username + password (Argon2id); every device has
  its own key, and the node keeps a list of each account's approved keys.
- **Real-time sync** — over WebSocket. Devices that were offline get only what
  they missed, and nothing is saved twice.
- **Media** — images and attachments, with a storage limit per account and
  automatic expiry.
- **Group calls and screen sharing** — optional, through a LiveKit server that
  the node can manage for you.
- **Roles and registration** — user, moderator and admin roles; registration
  can be open, invite-only or admin-approved.
- **Modules** — optional feature modules (for example Finance) that the admin
  can turn on or off; when one is off, the app hides it.
- **Single-origin web app** — the node can serve the built Flutter web app
  itself, so the web app needs no CORS setup.

## Quick start

You need Rust 1.85 or newer and a C compiler (for SQLite).

```sh
git clone https://github.com/KEEPEE/myhoodsocialnetwork-backend.git
cd myhoodsocialnetwork-backend
cargo build --workspace
cargo test  --workspace
cargo run -p node
```

The node looks for `config/node.toml` in the current directory and listens on
port 8123 on **all network interfaces** by default — on a public network put
it behind a firewall, or a proxy that requires authentication for the
endpoints that need no login. Smoke test:

```sh
curl http://127.0.0.1:8123/healthz     # -> ok
curl http://127.0.0.1:8123/node/info   # -> node_id, proto_version, epochs
```

Note: some read endpoints (for example `/members`) return content without a
login — on a public node keep them behind authentication.

`config/node.selfhost.example.toml` is a commented example for self-hosting.

## Documentation

- **[Technical details](docs/TECHNICAL.md)** — the deep dive: record envelope,
  wire protocol, storage, sync, deletion, media, calls, roles, web serving,
  modules.
- **[Self-host guide](docs/SELF-HOST-EN.md)** — run your own node with Docker
  or on bare metal.
- **[License](LICENSE.md)** — the full FSL-1.1-ALv2 license text.
- **[Releases](https://github.com/KEEPEE/myhoodsocialnetwork-backend/releases/latest)**
  — prebuilt node binaries.

## License

**FSL-1.1-ALv2** (Functional Source License 1.1, future license Apache-2.0).
In short: you may use, build, modify and run this backend for yourself, your
family, your club or your own company at no cost; you may not offer it to
others as a competing commercial product or service. Every release becomes
Apache-2.0 on its second anniversary. Third-party contributions are accepted
only with a signed contributor license agreement (CLA).

## Support development

People can also join the further development of the tooling behind the
project: [github.com/KEEPEE/wiki4ai](https://github.com/KEEPEE/wiki4ai).

Wiki4AI is built and maintained by Michal in his spare time. If it saves you
time or makes your team's docs easier to work with, a coffee (or more) would
mean a lot — every contribution helps keep the project moving. 🙏

Pay via Revolut: [revolut.me/michal4zvc](https://revolut.me/michal4zvc)

<div align="center">
  <a href="https://revolut.me/michal4zvc"><img src="docs/revolut-qr.png" alt="Revolut QR code" width="180"></a>
</div>