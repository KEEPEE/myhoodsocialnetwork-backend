# MyHood Social Network — backend: technical details

This document is the full technical deep dive of the node (see [README](../README.md) for the overview). Decision
identifiers (`D-xx`) refer to the project's internal decision register (ADR);
task identifiers (`MYHSN-xx`) refer to the project tracker.

Rust workspace for the backend of the P2P-style social network for small
communities. Users run their own nodes (server programs); the Flutter app
connects over WSS. This repository contains the **I/O-free core library**, the
**node server** and the **Finance module**.

Current status: the workspace has grown well beyond the initial B-series
(B2–B7: envelope, storage, channels, sequence allocator, epochs, accounts and
device keys, WS sync, members lookup, deletion, ephemeral media) and now also
covers group calls over LiveKit (F10), CORS and same-origin web serving (F12),
the role system (F14), the module system (F17) and the Finance module (F18+).
`cargo test --workspace` is the gate for every change.

## Structure

```
Cargo.toml            # workspace: crates/core + crates/node + crates/finance, resolver 2
config/node.toml      # node configuration (listen, data_dir, media, calls, http, modules, channels)
config/node.selfhost.example.toml  # commented self-hosting example
crates/core/          # sans-IO library — ZERO tokio/axum/rusqlite dependencies in the core
  src/lib.rs
  src/record.rs       # record envelope: raw bytes, BLAKE3(raw), two signature layers,
                      # salted blind hash, algorithm tags, tombstone/hide/erase (D-25, D-30)
  src/channel.rs      # channels, salt, node_epoch, seq allocator, reconciliation (D-25, D-10)
  src/seq.rs          # per-channel order: (channel, node_epoch, node_seq) (D-25)
  src/identity.rs     # account + device keys + attestations; node operational key (D-26, D-27)
  src/sync.rs         # watermark per channel, idempotent application by hash (D-24)
  src/storage.rs      # storage traits: append / get(hash) / range(channel, seq) / meta KV (D-29)
  src/wire.rs         # framing: 8B versioned header, Hello/HelloAck/Reject, minicbor (D-24)
crates/node/          # node server (package `node`, binary `myhsn-node`): axum REST + WS sync
  src/lib.rs          # lib + bin (D-31): build_router = healthz + REST + WS,
                      # same for main and integration tests
  src/main.rs         # config from TOML, tracing, open store, bind
  src/config.rs       # effective config (listen, data_dir) and validation
  src/store.rs        # RUSQLITE IMPLEMENTATION of the core traits — the only place with SQL (D-29);
                      # schema migrations via PRAGMA user_version
  src/auth.rs         # B4: Argon2id hash/verification of passwords, session tokens (hash in DB)
  src/api.rs          # GET/POST /channels, GET /node/info + B4: register, login, devices
                      # + B5.1: GET /members (pubkey → username)
  src/ws.rs           # B5: WS session — Hello/HelloAck/Reject, watermark catch-up,
                      # append with B4 gate, alloc_seq, stamping, push/Ack;
                      # B5.1: session logging (connect/Hello/Reject/disconnect)
  src/deletion.rs     # B6: deletion rules (evaluate before alloc_seq)
  src/roles.rs        # F14: role bitmask and registration policy helpers
  src/caps.rs         # protocol capabilities ("roles", "sync")
  src/calls/          # F10a: calls via LiveKit SFU — [calls] off|managed|external,
                      # LiveKitManager (download+SHA pin, child process, health, backoff),
                      # TokenService (JWT 60 s, kick), webhook membership check,
                      # REST /calls/{token,health,webhook,room/ensure}
  src/cors.rs         # F12d: HTTP layer — [http] allowed_origins, CorsLayer
                      # (preflight + ACAO) and `Origin` rules for the WS handshake
  src/media.rs        # B7: POST/GET /media — ephemeral blobs (D-33), quotas,
                      # TOML [media], lazy cleanup; files outside the log, metadata in the media table
  src/modules/        # F17a: module registry and configuration (enable/disable, limits)
  src/plugins/        # plugin system (subprocess converters), module id `plugins` (V1)
  src/web.rs          # MYHSN-147: static serving of the Flutter web build ([web])
  tests/ws_sync.rs    # B5 integration tests: real server + 2 WS clients
  tests/cors_http.rs  # F12d integration tests: preflight/ACAO + WS `Origin` 101/403
  tests/web_serving.rs# MYHSN-147 integration tests: cache classes, SPA fallback, traversal
crates/finance/       # F18: Finance module — deterministic numeric domain model (D-35):
                      # books, currencies and rates, accounts, categories, assets, budgets, ...
contracts/            # JSON fixtures (contract tests) for finance and members
```

## Build, run, test

Rust toolchain (rustc ≥ 1.85 per `rust-version`) and a C compiler (rusqlite
`bundled` compiles SQLite in C):

```sh
cargo build --workspace        # build (also --all-targets)
cargo test  --workspace        # run the test suite (see "Tests" below)
cargo run -p node              # run the node; it looks for config/node.toml in the CWD
```

The config file is found as `config/node.toml` relative to the current
directory, or the path can be set with the `MYHSN_NODE_CONFIG` environment
variable. Without a file, the node listens on `0.0.0.0:8123` (all network
interfaces) and stores data in `./data`; on a public network put the node
behind a firewall, or a proxy that requires authentication for the endpoints
that need no login. Logging goes through `tracing` (configurable via
`RUST_LOG`, default `info`).

Smoke test:

```sh
curl http://127.0.0.1:8123/healthz                       # -> ok
curl -X POST http://127.0.0.1:8123/register \
     -H 'content-type: application/json' \
     -d '{"username":"juraj","password":"a-long-enough-password",
          "device_pub":"<64 hex of the ed25519 public key>"}'   # -> 201 + session token
curl -X POST http://127.0.0.1:8123/channels \
     -H 'content-type: application/json' \
     -H 'Authorization: Bearer <session token>' \
     -d '{"name":"wall","kind":"wall"}'                  # -> 201 + channel id
curl http://127.0.0.1:8123/channels                      # -> list (the salt is not returned)
curl http://127.0.0.1:8123/node/info                     # -> node_id, proto_version, epochs
curl http://127.0.0.1:8123/members                       # -> {members: [{public_key_hex, username}]}
```

On a fresh node with default settings the first registered user becomes
admin, so that account can create the channel.

## B2 (MYHSN-4) — envelope per D-25 and SQLite storage

**Envelope** (`core::record`) is a canonical CBOR array of 13 elements in a
fixed order. Two signature layers apply (D-25):

1. **author layer** — `body_bytes` are the author's raw bytes (the core never
   reaches into them), `body_hash = BLAKE3(body_bytes)`, and `body_sig` is the
   ed25519 signature over exactly those bytes;
2. **node layer** — `stamp = (channel, node_epoch, node_seq, signed_by_node)`
   and `stamp_sig`, which signs
   `STAMP_DOMAIN || CBOR[fmt, algo, channel, epoch, seq, body_hash]` (the
   domain prefix prevents cross-protocol signature collisions).

Further rules: the envelope `hash` is `BLAKE3(canonical bytes)` and is
**not stored** in the envelope (it can be recomputed);
`blind_hash = BLAKE3(salt || body_hash)` with a per-channel salt (D-25:
without the salt you cannot tell that two records have the same content);
`AlgoTag` and `fmt` are separate versions/algorithms (D-22) and an unknown
value is rejected, not swallowed.

**D-30 deletion:** `Tombstone` and `Hide` change only state; `Erase` replaces
the content with the stub `Erase { target, reason }` — content gone, **reason
kept**. `erased()` is a view of the original record (same position, new hash,
`body_sig = NIL`, `blind_hash = NIL`); the physical replacement of the content
in the log is the job of B6, not B2 — in contrast, the log **does contain an
erase record** on its own sequence, signed by the node.

**Storage** (`node::store`) is a rusqlite (`bundled`) implementation of the
`RecordStore` + `MetaStore` traits from the core. The core stays sans-IO; SQL
lives only here. Schema versions are migrated in code via
`PRAGMA user_version` (no external file), WAL runs, `foreign_keys=ON` and
every write is in a transaction. `append` is **idempotent by hash** but rejects a position collision
`(channel, node_epoch, node_seq)` — the order must never be overwritten.

## Golden vectors (B2) — and how to verify them independently

Vectors G1–G3 are from **RFC 8032 §7.1** (ed25519); G4–G7 are our BLAKE3 and
the whole envelope. The tests `identity::tests::*` and
`record::tests::golden_*` assert them;
`cargo test -p core -- --ignored --nocapture` prints the current envelope
values.

| # | input | output |
|---|---|---|
| G1 | seed `9d61b19d…7f60` | pubkey `d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a` |
| G2 | same seed, empty message | sig `e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b` |
| G3 | seed `4ccd089b…a6fb`, message `0x72` | pubkey `3d4017c3…660c`, sig `92a009a9…0c00` |
| G4 | `BLAKE3("")` | `af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262` |
| G5 | `BLAKE3("myhood post 1")` / `BLAKE3("myhood chat")` | `8f60188b7a93aa38e00ec6035a27078facaaaf0eb9c1ef6f5401a1a2463fd3ed` / `ae274152736d5fd1a6c78e0f6c300786ae7efb6af08e788c07f656bfe0d57f79` |
| G6 | `BLAKE3("wall-salt-0001" ‖ G5)` | `4205c68b84bc574219fad1ad2bf0357bbb9fb5125a9b5a43c1866d53425cfe63` |
| G7 | whole envelope (post "moj prvy prispevok", channel `c0…c0`, epoch 0, seq 1) | see below |

G7 — canonical envelope bytes and their hashes:

```
AUTHOR      = 873600d1521917ecef71ad1c1003f76cea9c9814e839915a757072a62844ab0d
BODY_HASH   = c7ddc5870083178937b14ca0b4dae782e332d1dc5523fde5d97e923f651ee931
BLIND_HASH  = 1992e94b716c74ca676e760c8cf6548ba6c9e6e458b5707797b76686a19fe87b
ENV_HASH    = cf1675f8ec4bf1925d188cdaa9302d114414beee02ec3fae76cc2b22f7a447c5
BODY_SIG    = 4a44c73c40b652f7852b139491076d4480c4a766e8f28f310cce58da1879f99c
              63e19d3d09f269a8c6898db0ab2c698f0d46063d9eacc577594e4d1ccb18f30f
ENV_BYTES   = 8d0100005820873600d1…(13-element CBOR; the complete output is given by
              `cargo test -p core -- --ignored --nocapture`)
```

**Independent verification** (outside Rust, so the vectors cannot be confirmed
only by their own code) — the reference CLI `b3sum` 1.8.7 and `cryptography`
(OpenSSL ed25519), verified on 2026-11-12:

```sh
cargo install b3sum --locked          # reference BLAKE3 implementation
printf '' | b3sum                     # -> af1349b9…3262  (G4)
# G7: envelope hex -> bytes; BLAKE3 of the whole bytes = ENV_HASH,
#     BLAKE3(extracted body_bytes) = BODY_HASH,
#     BLAKE3(salt || body_hash)     = BLIND_HASH,
#     Ed25519PublicKey(author).verify(BODY_SIG, body_bytes) = OK
```

Result: all three hashes match `b3sum`, the signature verifies with OpenSSL
against the author's public key from the envelope, and **a one-byte change of
the body invalidates the signature**.

## B3 (MYHSN-5) — channels, node_seq, epochs

`core::channel` holds the I/O-free logic: `Channel` (id, name, kind
`wall`/`chat`/`mixed`, salt, `node_epoch`), `SeqAllocator` and `reconcile()`.
The node keeps the `channels` and `seq_counters` tables and **allocates the
order with a single SQL statement**:

```sql
INSERT INTO seq_counters (channel, node_epoch, last_seq) VALUES (?1, ?2, 1)
  ON CONFLICT (channel, node_epoch) DO UPDATE SET last_seq = last_seq + 1
  RETURNING last_seq
```

Atomic increment without a read-modify-write window. Note:
`RETURNING` on an UPSERT returns the value **after** the update, so the column
stores "last assigned", not "next" — otherwise the first allocation would
return 2.

**D-25 recovery from backup:** `restore_new_epoch()` increases `node_epoch` of
all channels by 1; records are **not deleted** (they keep the old epoch, so
nothing is lost and position collisions are avoided) and numbering in the new
epoch starts at 1. The test does this with a real copy of the `.db` file.

**Reconciliation** (D-24): the client sends `(node_epoch, {seq → hash})`; the
node returns `missing` / `mismatched` / `client_extra` plus a `stale_epoch`
flag. Key point: **the position is `(epoch, seq)`**, not `seq` alone — a
record at epoch 1 seq 1 is not the same position as epoch 0 seq 1, so it is
missing, not mismatched.

REST (channels and node info — authentication arrived in B4, see below;
**MYHSN-118:** the legacy `POST /channels` is **no longer** an
unauthenticated operation):

| endpoint | meaning |
|---|---|
| `GET /channels` | list of channels — **the salt is not returned** (D-25) |
| `POST /channels` | create `{name, kind}`; duplicate name → 409, bad kind → 400. **MYHSN-118 (variant B):** Bearer is mandatory (otherwise 401 `auth_required`); the legacy channel additionally requires the server admin or a moderator with the `MANAGE_CHANNELS` bit (otherwise 403 `insufficient_perms`). The shape `{"group": true}` is a private conversation (DM) — any logged-in active account may create it; the gate deliberately does not apply to it |
| `GET /node/info` | `node_id`, `proto_version`, `node_epoch`, and epochs plus `next_seq` per channel |

## B4 (MYHSN-6) — accounts, device keys, login (D-26)

The model per D-26: **an account is a set of device keys attested by the
node**, no escrow of private keys. A new device = attestation of a new key by
an already verified account; the history does not need revalidation
(revocation is a state of the key, not of the data).

**Argon2id** (`node::auth`, parameters deliberately documented):
`m = 19 456 KiB (19 MB), t = 2, p = 1` — the lower bound of the OWASP
recommendation for Argon2id (low-memory budget), because the node also runs on
weak hardware and login is not a frequent operation. 32 B PHC-encoded hash
(`$argon2id$v=19$…`), 16 B salt from the OS RNG. The cryptography is
deliberately **not in the core** — the core stays light for the WASM app and
login is a server operation; the core holds only the data shapes
(`Account`, `DeviceKey`).

**Session tokens:** 32 B from `OsRng`, hex on the wire; the `sessions` table
stores **only the BLAKE3 hash** of the token (never the token), expiry ~30
days (`SESSION_TTL_SECS`); expired rows are purged on every issue. The token
**never appears in logs** (not even on errors). Deviation from the literal
wording of the spec ("hash in MetaStore"): sessions have their own table —
what matters is hashed storage, not the specific KV key.

| endpoint | meaning |
|---|---|
| `POST /register` | `{username, password, device_pub, device_label?}` → 201 `{account_id, session_token, device}`; duplicate name → **409**, short password / bad key → 400 |
| `POST /login` | `{username, password}` → 200 `{account_id, session_token}`; wrong password **and** unknown account → **401** (same Argon work and same error text, so the response does not reveal whether the account exists) |
| `POST /devices` | attestation of a new key `{device_pub, label?, account_session?}`; token in the body or `Authorization: Bearer`; duplicate key → 409, bad token → 401 |
| `GET /devices` | list of devices (revoked ones with `revoked_at` — history, D-26) |
| `DELETE /devices/{id}` | revocation (idempotent); another account's ID → 404 |

Schema `user_version=2`: tables `accounts`, `device_keys` (UNIQUE
`account_id,public_key` + a partial index on active ones), `sessions`; the
migration from v1 is `ALTER TABLE records ADD COLUMN client_hash` + a partial
UNIQUE index (see B5). Tests cover the B4 criteria: two devices of one
account (both signatures verifiable), a revoked key is rejected on append,
wrong password 401, duplicate username 409.

**`node_id` (D-27):** until root-key management arrives (C phase), `node_id` is
derived from the **operational stamping key** — a 32 B seed is generated once
at the first migration and persisted in `meta` under `node_key_seed`;
`node_id = public key`. On upgrade from B3 the value changes once (the
`node_id` field in `/node/info` stays; the meaning is stable from this
release on).

## B5 (MYHSN-7) — WebSocket sync (D-24, D-29)

`GET /ws` — a thin layer over WSS: every binary message is a frame from
`core::wire` = **8 B header** `ver(1) | type(1) | channel(2) | len(4, big-endian)`
+ minicbor payload. The version is in the header of every frame (D-22).

| type | direction | payload |
|---|---|---|
| `Hello` (1) | client → node | `[proto_min, proto_max, [caps], [[channel, epoch, seq], …]]` — watermark = highest applied position per channel |
| `HelloAck` (2) | node → client | `[version, [caps], [[channel, epoch], …]]` — the node's caps (`sync`) are the protocol authority |
| `Reject` (3) | node → client | `[code, reason]`; codes: 1 = version, 2 = handshake, 3 = record (e.g. a revoked or unknown key), 4 = protocol |
| `Ping` (4) | both directions | heartbeat (protocol-level Ping/Pong is handled by axum itself) |
| `Pong` (5) | node → client | answer to `Ping` (MsgType) |
| `Sync` (6) | both directions | set-reconciliation (logic from B3); transport over WS is a follow-up (F2) |
| `Record` (7) | client → node → clients | canonical envelope bytes |
| `Ack` (8) | node → client | `[final_hash, channel, epoch, seq]` |

The numbers in the table are exactly `core::wire::MsgType` (B5.1 fix
MYHSN-19 — before it, `Record` was 4 and `Sync`/`Pong` 5/7, which did not
match the code).

Session: the client sends `Hello` (first message, otherwise `Reject` code 2;
timeout 10 s). A version range that does not fit → `Reject` **code 1** and
close. Then the node **registers the session before the catch-up query** and
sends the missing records: for every watermark
`RecordStore::range(channel, epoch, seq+1)` (limit 500 per session). Push and
catch-up can overlap — a duplicate is handled by idempotent application by
hash (D-29); loss is not possible.

The client sends the envelope with a **placeholder stamp** (epoch/seq 0,
`signed_by_node` zeros, `stamp_sig = None`) — the client cannot know the order
anyway. The node: `Envelope::validate()` (body_hash + author signature), the
author must be an **active device key**, otherwise `Reject` code 3 (B4 gate —
revoked key), `alloc_seq`, fill in the stamp, recompute `blind_hash` with the
channel salt (the client does not know it, D-25), sign the stamp with the
operational key and insert. `Ack` contains the **final hash** of the stamped
envelope.

**Idempotency (criterion c):** the final hash depends on the order, which the
node adds — a duplicate message would have a different hash, therefore the
node deduplicates by `client_hash = BLAKE3(received bytes)` (column
`records.client_hash`, partial UNIQUE). The same message → `Ack` with the
original position, nothing is added; a race of two identical messages is
solved by re-querying.

Blobs travel outside WS over HTTP (D-24) — the `POST/GET /media` endpoints are
in B7 (MYHSN-9, D-33), see the **Media** section below. Integration tests
(`tests/ws_sync.rs`, real axum server on an ephemeral port + 2 WS clients):
push within 2 s, watermark catch-up exactly the missing records, idempotent
duplicate, `Hello` with a bad version → `Reject` code 1, revoked key →
`Reject` code 3.

### B5.1 (MYHSN-19) — members lookup and WS logging

- **`GET /members`** (no auth): `{members: [{public_key_hex, username}]}` for
  all **attested and not revoked** device keys — one SQL query
  (`device_keys` JOIN `accounts`, `revoked_at IS NULL`). The node thus gives
  the app a key → name map, so other people's posts show a username instead
  of a key fingerprint.
  The response contains only public data (the username is public on the node,
  the key is a public key) — no passwords, emails or tokens (GDPR minimum).
- **WS logging** (`ws.rs`): every session logs `ws connect`, `ws hello`
  (version range, caps, number of watermarks), `ws reject` (code + reason) and
  `ws disconnect` (reason) at **INFO**; the peer IP and the number of caught-up
  records at **DEBUG** (`RUST_LOG=debug`). Logs contain no message content and
  no tokens — only anonymous session ids and protocol metadata (an IP is
  personal data, hence DEBUG only). `main.rs` starts the server with
  `into_make_service_with_connect_info`; integration tests run without it —
  the `MaybePeer` extractor handles both cases.
- The message-type table above matches `wire.rs` (B5.1 fix).

## B6 (MYHSN-8) — deletion: tombstone / hide / erase (D-30)

Deletion is not `DELETE FROM records`. Decision **D-30** defines three
operations with different effects, and all of them are written **as a log
record** — append-only holds for deletion too (D-25); every record has its own
order.

| kind | who may | effect | what remains |
|---|---|---|---|
| `Tombstone(target)` = 3 | **only the author** of the target | the target disappears from the channel view | position, author, proof that something was there |
| `Hide(target, reason)` = 4 | **anyone, for themselves** | hidden only for the author of the hide record | the target for others, the reason in the record |
| `Erase(target, reason)` = 5 | **only the author** of the target | the target's content is **physically** replaced | **reason**, position, author; blind hash → NIL |

Where it lives: the rules in `crates/node/src/deletion.rs`, the physical
content replacement in `Store::insert_record_erasing`, the readable view in
`Store::visible_range`, the WS hookup in `ws::process_record`. The core
(`core::record`) holds only the format — `Payload::{Tombstone, Hide, Erase}`
and `Envelope::erased()`.

### Why the rules live outside `ws.rs`

Verifying the target needs **a look into the log** (the target exists, it is
from this channel, and the target's author is the one who signed the deletion). That is not a protocol
matter, hence `deletion::evaluate(store, env) -> Effect`. It is called
**before** `alloc_seq`, so a rejected record **does not allocate order** —
otherwise every rejected deletion would leave a hole in the channel order and
gaps would make the log harder to audit. A test measures it: after a rejected
foreign tombstone the next post has `seq 3`, not `seq 4`.

The order of steps in `process_record` is not an accident: idempotency by
`client_hash` comes **before** the deletion evaluation. Otherwise a repeated
erase would hit "target already erased" and the client would get a `Reject`
instead of an idempotent `Ack` (D-29).

### Erase leaves two records in the log — and how they differ

One erase writes:

1. the erase **action** — a new record at the end of the log, signed by the
   author, `target` = the hash of the post **as the client knows it**;
2. the **replaced row** of the target at its original position —
   `kind = Erase`, `body_sig = NIL`, `target` = **the same hash**.

The distinguishing mark is the **NIL author signature**: `Envelope::erased()`
sets it and the node does not complete it when replacing the content (there is
nothing to sign), while the action is always signed by the author.
`deletion::evaluate` therefore **rejects** an erase record from a client with
a NIL signature — NIL is reserved for the node. Without this rule a client
could insert a record into the log that masquerades as a replaced row.

`target` is the **hash of the record**, not the hash of its content: the
client knows the record hash (it is the post id in its cache) and both records
must point at the same value, otherwise they would not pair in the view and a
reader would see the placeholder twice. The content hash is exactly what erase
removes.

The physical replacement happens in the **same transaction** as inserting the
action: if it failed, the rollback would delete the action too. The log
therefore never contains a reason with kept content — and that is the B6
criterion.

### Readable view (`visible_range`)

`RecordStore::range` stays the **raw log** (core contract, D-29). WS catch-up
and `GET /channels/{id}/records` read `visible_range`, which evaluates the
deletion records in one scan:

- tombstone → the target is **not returned** (the choice "return the target
  with an acknowledged tombstone" would force the app into two states where
  D-30 says "the post is gone");
- hide → the target is not returned, but only if `reader` equals the author
  of the hide;
- erase → the replaced row is returned and **the action is skipped**, if the
  replaced row is in this scan. The action is **not skipped** for a reader
  whose watermark is past the target: that reader does not see the replaced
  row and learns from the action exactly which post to delete from its cache.

`limit` applies before filtering, so the returned count can be lower — it is
not a paging contract (paging will come with `Sync`, F2); the limit is only
protection against a large result set.

### REST for inspection (diagnostics, no auth)

- `GET /records/{hash}` — **raw log**: kind, author, position and decoded
  content. After erase it returns **404** for the old hash, because the
  identifier is BLAKE3 of the bytes and those changed (D-25).
- `GET /channels/{id}/records?from_epoch=&from_seq=&limit=&reader=<hex>` —
  **readable view**: what the reader actually sees.

Both return decoded content and have **no authentication** (like
`GET /members`) — deliberate on a pilot LAN node (tests, diagnostics); on a
public node the content belongs behind a session token. Self-hosters on a
public address should put a proxy or firewall in front of this.

### MVP limitations (deliberate, not bugs)

- **When B6 was built, there were no roles.** The original D-30 splits hide
  (moderator) and erase (operator, node signature). The B4 accounts had **no
  roles** and no admin key existed, therefore erase was signed by the
  **author** and the node added no own signature. Consequence: erase does not
  fully cover a binding GDPR "order of the operator" — it is an erase on
  author request (`EraseReason::AuthorRequest`). Roles arrived later (F14a)
  and deletion rules were extended (F14d lets moderators and channel admins
  delete foreign posts); the record format did not need to change.
- **Hide does not filter per-reader over WS.** A WS session has no
  authentication (B5), the node does not know who reads. The hide record is
  therefore sent and **the client applies the filter** in its cache. The REST
  filter exists via `?reader=`.
- **Prune (scheduled erase) does not exist.** D-30 defines it as erase with
  deferred execution; without a scheduler in the MVP it stays open.
- **Replication of erase between nodes** (binding for replicas and caches) is
  an I2/I3 task — the physical replacement is local and atomic; transfer
  between nodes has not been tested.

### B6 tests

Unit (`core::record`): roundtrip of all kinds, reason codes, **backwards
compatibility** of the erase payload arity 3 (an older client reads the new
record), `erased()` per D-30.
Unit (`node::deletion`): own tombstone: own ✓ / another author's ✗, erase requires the
author, hide allowed for anyone, unknown target, cross-channel, lying about
the target kind, double erase (via the old hash → `TargetMissing`, via the new
one → `AlreadyErased`).
Unit (`node::store`): tombstone disappears from the view but not from the raw
log, hide only for its author, **erase physically swaps bytes** (a direct SQL
query on `raw`, `author`, `blind_hash`, position) and the reason stays, the
erase action is not repeated, a duplicate deletion record is idempotent.
Unit (`node::api`): `GET /records/{hash}` content + 404 after erase,
`GET /channels/{id}/records` with tombstone and per-reader hide.
Integration (`tests/ws_sync.rs`, real server + WS clients): tombstone removes
the post from catch-up and the client above the target receives the tombstone,
another author's tombstone → `Reject` **without allocating order**, duplicate → `Ack`,
erase removes content and keeps the reason (measured before/after on bytes),
the client above the target receives the erase action with the hash from its
cache, hide is accepted from anyone and filtered only for its author.

## B7 (MYHSN-9) — media: upload/download with quotas, ephemeral blobs (D-33, D-24, D-25)

Images and attachments are **not** part of the append-only log — if they were,
they could not be erased (decision **D-33**). They therefore live beside the
log: **files on disk** in `<data_dir>/media` and **metadata** (size, hash,
expiry) in the SQLite `media` table (migration **v3**). Only a *reference*
enters the log — `Payload::ChatMsg` has an optional `media` field (hex blob id
+ BLAKE3 hash + thumbnail dimensions), which the client downloads from
`GET /media/{id}`. The blob travels over **HTTP**, not over WS (D-24).

Reference format in the message body (`core::record::Payload::ChatMsg`):

- text message: `[2, text]` — arity **2**, unchanged since B2 (backwards
  compatibility, golden vectors hold);
- message with an image: `[2, text, media_id_hex, hash_hex, width, height]` —
  arity **6**; the decoder accepts both (2 and 6), any other arity is
  `BadCbor`. The first element is always the kind `2` (ChatMsg), so the
  envelope stays valid for the node.

Endpoints:

| endpoint | meaning |
| --- | --- |
| `POST /media` | body = **raw bytes** (`application/octet-stream`), header `Authorization: Bearer <session token>`. Verifies the session → **401** without it; size → **413** above `max_upload_bytes`; account quota → **507 Insufficient Storage** above `max_bytes_per_account`; otherwise stores file + record and returns **201** `{id, url, expires_at, hash}`. `id` = hex of 32 random bytes (unguessable), `hash` = BLAKE3 of the content. |
| `GET /media/{id}` | **no auth** (the id is unguessable) → **200** with bytes and `Content-Type: application/octet-stream`; **404** for an unknown or invalid ID, after expiry, or if the file is missing (then the orphan row is deleted too). |

Codes: `401` invalid session · `413` single upload over the limit · **`507`**
account quota exhausted (documented choice: 507 is the registered IANA code
for "server full"/WebDAV quota; 429 is for rate limiting, and 452 is not a
standard code) · `404` expired/unknown.

Quotas and retention (D-33) are set by **the operator in TOML** — the
`[media]` section is **optional**, its absence = defaults (backwards
compatible with an old `node.toml`):

```toml
[media]
max_upload_bytes      = 8388608    # 8 MiB — cap for a single upload
max_bytes_per_account = 209715200  # 200 MiB — sum of non-expired blobs per account
ephemeral_ttl_secs    = 86400      # 1 day — TTL of an ephemeral blob
# dir = "./data/media"             # optional; otherwise <data_dir>/media
```

**Lazy cleanup (D-33):** expired rows and their files are deleted **on every
upload and download** — at this stage without cron or a dedicated thread.
Cleanup therefore depends on node **activity**, because only uploads and
downloads trigger it (same philosophy as Retention erase,
`EraseReason::Retention`). Tests cover: roundtrip (identical hash + bytes),
`413` over the limit, `507` at quota, expiry → `404` **and the deleted file**,
`401` without auth, `404` unknown id, and configuration (defaults when the
section is absent, `dir` override).

## Calls (F10a, LiveKit SFU)

The `[calls]` section in `node.toml` (see `config/node.toml`), default
`mode = "off"`.

- `managed`: the node downloads `livekit-server` 1.13.11 from the GitHub
  release, verifies the **SHA-256 against a pin in code**
  (`calls/manager.rs`, `RELEASES`), installs into
  `<data_dir>/addons/livekit/1.13.11/`, generates `livekit.yaml` (0600) and
  keeps it as a child process: health `GET http://127.0.0.1:7880/` every 5 s,
  restart with backoff 1→60 s, logs into the `livekit` tracing target
  (`RUST_LOG=info,livekit=warn` quiets them). Linux: `PR_SET_PDEATHSIG`,
  Windows: Job Object — LiveKit never outlives the node.
- `external`: `livekit_url` + `api_key` + `api_secret`; the webhook URL
  `…/calls/webhook` must be configured in LiveKit manually.

Endpoints: `POST /calls/token` (Bearer session, body `{channel, device_pub?}`
→ `{url, token, room, can_moderate}`; token TTL 60 s), `GET /calls/health`,
`POST /calls/webhook` (LiveKit JWT signature + SHA-256 of the body; a
non-member is removed via `RemoveParticipant`), `POST /calls/room/ensure`,
`POST /calls/kick` (F10d, see below). Device revocation (`DELETE /devices/{id}`)
kicks it out of all calls.

### Moderator kick (F10d, MYHSN-39)

`POST /calls/kick` with a Bearer session and body `{room, identity}` — `room`
is exactly what the client received in `POST /calls/token` (hex channel id),
`identity` is the participant identity `D<base32>` from the call list. The kick
goes through `TokenService::kick` (`RemoveParticipant`); LiveKit sends
`RoomDisconnected` to the participant — both sides see the exit within ~1 s.

**Authorization is node configuration, not a data model.** `[calls]
moderators = ["anna"]` in `node.toml`. Why: when F10d was built, the node had
no roles — the comment in [calls/mod.rs](../crates/node/src/calls/mod.rs) says
it plainly ("the concept of an admin/operator of the node does not exist in the
MVP"); roles arrived later (F14a), but call moderation still uses this list.
It is deliberately **per node**: a moderator on one node is not a moderator on
another, which is exactly what multi-node (F5) wants. An empty list = nobody
moderates (403 for everyone).

Ladder: 503 (calls disabled) → 400 (bad `room`/`identity` shape) → 401
(session) → 404 (channel does not exist) → 403 (not a moderator) → Server
API. The client learns the right from the `can_moderate` field in
`POST /calls/token` — not from `GET /calls/health`, which is **public**
without authentication and would leak the moderator list to anyone. Defense is
on both ends: the app hides the button, and the node returns 403 anyway (the
client may be old).

Integration test with the real binary (network, ports 7880–7882):
`cargo test -p node -- --ignored livekit_manager_real`.

### Known limitations of F10a.1 (deliberately out of scope)

- **No channel ACL yet.** The membership gate is the single function
  `calls::device_may_join` and today it is identical to the WS append gate:
  the channel must exist and the device must be attested and not revoked.
  When per-channel membership arrives, **only** that function changes — mint
  and webhook call it the same way, so they tighten together.
- **A node behind NAT/Docker must set `node_ip`.** `rtc.use_external_ip`
  stays `false` (CGNAT out of scope; the public IP is determined explicitly).
  In `managed` mode therefore set `[calls] node_ip` to the IP clients actually
  see, and publish ports **7880/TCP, 7881/TCP, 7882/UDP** — without that
  WebRTC media never connects although signal and token pass.
  `use_external_ip` (public-IP auto-detection) exists in `render_config` but
  nobody enables it.
- **Windows: the whole node cannot be cross-compiled** (rusqlite + ring need
  a mingw/nasm toolchain). The `calls` code for Windows (Job Object, `.zip`
  unpack) compiles for `x86_64-pc-windows-gnu` without warnings, but was
  **not run** on Windows. ARM LiveKit was not tested on hardware either.
- **macOS has no LiveKit server binary** (release assets are linux + windows
  only) → `managed` on macOS is not supported; dev use goes through Docker.
- **Token TTL 60 s is an admission ticket, not a session.** LiveKit renews
  the connection itself, but after a repeated reconnect the client must ask
  for a new token (`POST /calls/token`) — that is F10b (client layer).
- **`POST /calls/room/ensure` verifies session and channel existence, not
  membership** — creating an empty room is harmless (it disappears after
  `empty_timeout` 300 s) and the real door to the call is held by
  `POST /calls/token` + webhook.

## Web client: CORS and `Origin` check (F12d, MYHSN-47)

The web app (F12) runs on a different address than the node (web origin vs.
node origin) — hence **cross-origin**. Without CORS headers the browser drops
every response (`ERR_FAILED`) even though the node answered 200. The `[http]`
section in `node.toml` is **optional**: without it the defaults from
`cors::default_allowed_origins` apply (two pilot web origins + three
temporary dev-only ones, meant to be removed with TLS/domain).

```toml
[http]
allowed_origins = ["http://web.example.com:8080", "https://myhood.example.com"]
```

`allowed_origins` are **exact** origin strings (`scheme://host:port`, no
trailing `/`); an explicit list **replaces** the defaults, it does not extend
them. The node makes two independent things from it:

1. **REST/HTTP — `CorsLayer`** (`tower-http` 0.6, feature `cors`).
   `AllowOrigin::list` → ACAO of exactly that origin (never `*`), methods
   `GET/POST/PUT/PATCH/DELETE/OPTIONS`, headers `authorization` +
   `content-type`, `allow_credentials(false)` (authentication is a Bearer
   token, not cookies), `max_age` 3600 s and `Vary: Origin` automatically.
   Preflight is necessary: `authorization` and `application/json` are not
   CORS-safelisted, so without it the app would never call.
   **`CorsLayer` is the last `.layer()`** in `build_router_with_calls`, i.e.
   the topmost: on `OPTIONS` (with `Access-Control-Request-Method`) it
   answers before any routing, and on every further response — including
   **401 and 404** — it attaches ACAO. If it were under the routes, the
   browser would report a CORS error instead of the 401 on an invalid token.
2. **WebSocket — own `Origin` check** (`ws::ws_handler`,
   `cors::check_ws_origin`). WS is **not** subject to the CORS spec (no
   preflight; the node may answer without `Access-Control-Allow-*`), but
   without the check **CSWSH** is a risk: identity lives in the `Hello`
   frame, not in a header, so any page could open a WS and send `Record`s.
   Rules: `Origin` missing → **allow** (native `dart:io` clients and the `lk`
   bot do not send it); `Origin` in the list → allow; `Origin` equal to its
   own host (`http://`/`https://` + `Host` header) → allow, so an app served
   directly by the node works; otherwise **403** before `on_upgrade` (no
   frame is read) + WARN to the log.

Tests: unit in `cors.rs` (TOML backwards compatibility, normalization, the
`Origin` matrix), integration in `tests/cors_http.rs`.

## Static serving of the web app on one origin (`[web]`, MYHSN-147)

While the web app runs on a different address than the node, the browser needs
CORS on every call. The `[web]` section in `node.toml` is **optional** and its
absence means serving **disabled** — node behaviour is then byte for byte the
same as before (`GET /` stays a text node info, no static files, no fallback).
When the operator/CI writes a built Flutter web build (`flutter build web` →
contents of `build/web`) into a directory and uncomments the section, web app
and API run on **one origin** and the web app needs no CORS setup (the
`[http]` headers stay for cross-origin clients — nothing changes for the
native app).

```toml
[web]
root = "/srv/myhood/web"   # MANDATORY key — directory with the build (index.html, assets/, …)
mount = "/"                # OPTIONAL — path under which the app runs (default /)
```

`[web]` without `root` is a configuration error (exit 78, MYHSN-124), not a
silent disable — disabling is done by omitting the whole section.

Behaviour with the section enabled (layer `node::web`, `WebStatic`):

1. **API has precedence** — serving is the router's `fallback_service`, i.e.
   it catches ONLY paths no explicit route answers (`/healthz`, REST API,
   `/m/...`, `/ws`, `/media/...`, `/calls/...`, `/plugins`). Precedence is
   guaranteed by the routing structure, not by layer order; `CorsLayer` stays
   the last `.layer()` as always.
2. **SPA fallback** — a path without a real file (deep-link / refresh of
   client-side routing) gets `index.html`, so Flutter routing works.
3. **Cache headers** — decided by **file name** (not "asset vs. index"):
   - `index.html` (incl. SPA fallback) and **stable names** →
     `Cache-Control: no-cache`. The browser revalidates via `Last-Modified`,
     which `ServeDir`/`ServeFile` sends (cheap 304s), so after deploying a new
     app version the new build reaches everyone without waiting for expiry.
   - `Cache-Control: public, max-age=31536000, immutable` (a year) gets
     **ONLY a file with a content-hash in the name** (`name-<hash>.ext`, where
     `<hash>` has ≥ 6 `[A-Za-z0-9]` chars — at least one digit — right before
     the extension). Those are per-build immutable.
   - The standard `flutter build web` output (`main.dart.js`,
     `flutter_bootstrap.js`, `assets/AssetManifest.bin.json`,
     `assets/FontManifest.json`, `fonts/…`, `icons/…`, `favicon.png`,
     `manifest.json`, `version.json`, `service_worker.js`) has **no hash in
     the names**, so everything goes through revalidation.
4. **Security** — no escaping from `root`: the `..` segment (also
   percent-encoded `%2e%2e`), a backslash in the path and an invalid `%`
   escape are rejected 404 before touching a file. `ServeDir` (tower-http,
   feature `fs`) has the block too, but the layer verifies it before —
   otherwise a traversal query would pass as an "unknown path" through the SPA
   fallback (200 with `index.html`) instead of 404.

Implementation note: `ServeDir`/`ServeFile` return a response with
`UnsyncBoxBody`, which axum 0.8 cannot accept directly as a handler response, so
`WebStatic` bridges the body to `axum::body::Body` and adds `Cache-Control`
per cache class of the path (`cache_control_for`).

Tests: unit in `config.rs` (absence = disabled, values, typo/missing `root` =
78) and `web.rs` (percent-decode, traversal detection, cache decision),
integration in `tests/web_serving.rs`.

## Roles and registration (F14a, MYHSN-56)

Three-tier roles (`user` / `moderator` / `admin`) + a moderator permission
bitmask, a registration policy and single-use invitations. Materialized state
lives in the `accounts` columns (migration V5); **the audit of every change is
an envelope of kind 6 (`GrantRole`) / 7 (`RevokeRole`) in the system
channel** — state and audit in one transaction, the audit written by the node
itself (author = operational key, `by`/`by_device` in the body; the admin's
device key never leaves the device, D-26).

**Policy** (`[auth] registration_policy`, default `open` — an old `node.toml`
behaves identically): `open` | `invite_only` | `admin_approved`. Effective
policy = runtime override from `PUT /admin/settings` → TOML → default. First
admin: without `bootstrap_admin` the first registered user; with it only a
matching name (also at start if the account already exists). On a node without
an admin a candidate passes even without an invitation (otherwise nobody
could ever get into an `invite_only` node).

**API** (errors with a machine code in JSON `{"error","code"}`):

- `POST /register` + optional `invite`; `invite_only` without → 403
  `invite_required`, invalid → 400 `invite_invalid`, `admin_approved` →
  403 `account_pending` (account exists, without a token);
- `POST /login` pending → 403 `account_pending`; `/me` and `/login` return
  `role`/`perms`; `GET /node/info` + `has_admin`, `system_channel` (the system
  channel is not in the channel list);
- `POST /admin/roles` `{account: name|hex id, role, perms?}` /
  `{account, revoke:true}` — admin only (403 `admin_required`), perms only for
  moderator (400), unknown bits 400, last admin 409 `last_admin`;
  a grant approves a pending account;
- `DELETE /admin/users/{id}` — reject of pending accounts only
  (400 `not_pending`);
- `GET/PUT/DELETE /admin/settings` — policy + `source` (meta|config);
- `GET/POST /invites`, `DELETE /invites/{id}` — admin or moderator with the
  `INVITE_USERS` bit; token single-use, only the BLAKE3 hash in DB.

**Permission bitmask** (`myhsn_core::roles`): `MODERATE_CHANNELS=1<<0`,
`DELETE_POSTS=1<<1`, `INVITE_USERS=1<<2`, `MUTE_ACCOUNT=1<<3`,
`MANAGE_CHANNELS=1<<4`. In F14a only `INVITE_USERS` is enforced (invitations);
the remaining bits are declarative for follow-up features. Admin canonically
has `perms = 0` (has everything).

**WS compatibility (binding):** an old app drops an unknown `MsgType` and
ends the session — hence the `"roles"` cap in `Hello.caps`:

- `Hello` + optional 5th element (session token hex), `HelloAck` + optional
  4th element `[role, perms]` — only for clients with the `roles` capability
  and a valid token;
- `RoleUpdate` (MsgType 9) and audits from the system channel go **only** to
  sessions with the cap; older sessions do not see the system channel, not
  even in the epoch list;
- an external client cannot append into the system channel (the node answers
  with `Reject`) nor send kind 6/7.

`[calls] moderators` (F10d) stays — the call kick is still governed by the
config list, not by roles.

Tests: unit `core::roles` + `core::wire` (roundtrips of 3/4/5-element
messages), `store.rs` (atomic registration, single-use invitations,
last-admin invariant, audit in the log), `api.rs` (policy and error-code
matrix, grant/revoke, invitation visibility), integration `tests/ws_sync.rs`
(gating old vs. roles client + `RoleUpdate` push after a REST grant).

## Modules and Finance (F17 / F18+)

The node carries a **module registry** (`crates/node/src/modules/`,
F17a/MYHSN-71): modules are built-in feature units the admin enables or
disables (`/admin/modules`, `[modules]` in `node.toml`). The design intent is
that the server is the authority: a disabled module's surface is not served,
and the app hides the UI of a disabled module. The `[modules.<id>]` entries
carry, besides `enabled`, the module's **limits** (declared by the module
itself via `Module::limits()`: key, initial value, allowed range — e.g.
`hello` has `max_items`, `label_max_chars`, `qty_max`; Finance has
`max_books`, `attachment_max_bytes`); the node validates them
(`myhsn_core::modules::validate_limits`). The sample `node.toml` ships
`hello` and `finance` both `enabled = false`.

**Finance (`crates/finance`, F18+)** is the first real module: a clean
deterministic numeric model per decision **D-35** — amounts are **i64 in minor
units** (ISO 4217 scale; custom and crypto currencies max 8 decimal places),
rates, share prices and quantities are `rust_decimal` stored in SQLite as
**canonical TEXT, never REAL** (REAL round-trip loss is exactly what D-35
avoids). The crate covers books, currencies and rates (MYHSN-77/F18b), the
account domain (MYHSN-78/F18c), categories, assets, budgets and more; its REST
surface lives under `/m/finance/…` and its contract fixtures in
`contracts/finance/`.

The registry also reserves a `plugins` module id (V1) for the plugin system
(subprocess converters, `crates/node/src/plugins/`).

## Roadmap status (from the implementation plan)

- **B2 (MYHSN-4)** ✅ storage (rusqlite implementation of the `storage`
  traits), envelope, golden vectors
- **B3 (MYHSN-5)** ✅ per-channel order + `node_epoch` on recovery
- **B4 (MYHSN-6)** ✅ identity: device keys, attestations, Argon2id login,
  revocation; `node_id` temporarily derived from the operational key (root
  key and its management: C phase)
- **B5 (MYHSN-7)** ✅ WS sync: Hello/HelloAck/Reject, watermark range
  catch-up, append/push/Ack, idempotency by `client_hash`; the `snow`
  handshake (D-24) and the `Sync` message over WS are follow-ups (F2); TLS
  (axum-server) will be enabled in I1
- **B5.1 (MYHSN-19)** ✅ members lookup (`GET /members`), WS session logging
- **B6 (MYHSN-8)** ✅ deletion in the log: tombstone/hide/erase applied to the
  readable view (`visible_range`), erase **physically** replaces content and
  keeps the reason
- **B7 (MYHSN-9)** ✅ quotas/retention (D-33): `POST/GET /media`, ephemeral
  blobs outside the log with TTL, per-account quotas, TOML `[media]`, lazy
  cleanup
- **I1** build and deploy on the pilot node (healthz already exists)
- **F10** ✅ calls over LiveKit SFU (see above) · **F12** ✅ CORS + web ·
  **F14** ✅ roles and registration (see above) · **F17/F18** ✅ modules and
  Finance (see above)

## Conventions

- Code identifiers in English; internal comments/documentation historically in
  Slovak.
- No secrets in the repository (tokens/keys go through env, not into TOML).
- Decisions D-24…D-35 (internal ADR register) are binding.

## Verified crate versions (crates.io, live `cargo add` + Cargo.lock)

| Crate | Version in Cargo.lock | Note |
|---|---|---|
| axum | 0.8.9 | exactly per D-24, feature `ws` |
| axum-server | 0.9.2 | exactly per D-24, feature `tls-rustls` |
| tokio | 1.54.1 | 1.x per spec |
| tokio-tungstenite | 0.30.0 | direct dependency per D-24; axum 0.8.9 has 0.29.0 internally (transitive, they coexist) |
| rustls | 0.23.46 | 0.23 per D-24 |
| minicbor | 2.3.1 | exactly per D-24 — **requires explicit feature `std`/`alloc`** (since 2.x it has no default features) |
| rusqlite | 0.40.2 | feature `bundled` (compiles SQLite in C, needs `cc`) — **only in node** |
| toml | 1.2.1 | configuration reading |
| tracing / tracing-subscriber | 0.1.44 / 0.3.23 | logging, feature `env-filter` |
| argon2 | 0.5.3 | per spec 0.5 — B4 login runs on this line (0.6 would add a PHC-rules migration on top; kept deliberately) |
| rand_core | 0.6.4 | **B4:** OS RNG for salt and session tokens |
| futures | 0.3 | dev-dependency: `split()` of WS clients in B5 integration tests |
| ed25519-dalek | 2.2.0 | 2.x per spec — **in the core** (computation, not I/O) |
| blake3 | 1.8.7 | 1.x per spec |
| serde | 1.0.229 | derive, needed for TOML config deserialization |
| serde_json | 1.0.154 | JSON bodies of REST responses (B3) — only in node |

No version needed to change — all required exact versions (axum 0.8.9,
axum-server 0.9.2, tokio-tungstenite 0.30.0, minicbor 2.3.1, rustls 0.23,
argon2 0.5, ed25519-dalek 2, blake3 1) exist on crates.io and were verified
with a live `cargo add` (2026-11-11). Additions: `serde` (necessary for TOML),
feature `std` on minicbor (without it 2.x cannot encode into `Vec<u8>`),
`serde_json` for REST.

## sans-IO check (D-29)

The `core` crate must not contain tokio/axum/rusqlite. Verified on
2026-11-12 (`cargo tree -p core`, default features and
`--features client,server`):

```
core v0.1.0
├── blake3 v1.8.7
├── ed25519-dalek v2.2.0
└── minicbor v2.3.1
```

`grep -cE 'tokio|axum|rusqlite'` over both trees → **0**. D-29 forbids I/O
frameworks (tokio/axum/rusqlite) in the core, **not cryptography** — BLAKE3
and ed25519 are pure computation, hence `ed25519-dalek` lives in `core` (B2)
and `rusqlite` stays exclusively in `node`.

**Crate naming:** the package is called `core` (per spec, `cargo tree -p core`
works). In `crates/node` it is imported under the alias `myhsn_core`
(`myhsn_core = { package = "core", path = "../core" }`), because a dependency
named `core` shadows the sysroot crate `core` in absolute macro paths (e.g.
`#[tokio::main]` emits `::core::future::…`).

## Tests

`cargo test --workspace` is the gate. The suite is split:

| crate | what the tests cover |
|---|---|
| `core` | golden vectors G1–G7, CBOR determinism (same envelope → same bytes), only the author's key verifies the signature; a changed body byte breaks hash and signature, blind hash without salt does not reveal content, tombstone/hide/erase (D-30), rejection of unknown versions and tags, seq allocator 1-2-3, epoch recovery, reconciliation (missing/mismatched/extra/stale_epoch), **B4** Account/DeviceKey (only the hash is stored, as a PHC string that includes its parameters; active-until-revocation; two keys verify), **B5 wire** framing: Hello with watermarks + legacy 3-field Hello, HelloAck epochs, Reject codes, Ack, rejection of short fields, **B7** `ChatMsg` with media: roundtrip arity 6 + **backwards compatibility** (text = arity 2, prefix `0x82 0x02`, old body → `media: None`), **B6** erase payload arity 4 + **backwards compatibility** (old 3-field body → `target_kind = Post`, foreign kind code → error), `erased()` per D-30 (content gone, reason kept, NIL blind hash and signature, target = hash of the record) |
| `node` (unit) | schema + WAL + **migration from v1 with data**, append → range, idempotent append, position collision, meta KV, persistence of the operational key seed (`node_key_seed`) and `node_id`, channels, **B3a/b/c** seq/epochs/reconciliation, REST handlers, **B4** Argon2id roundtrip + parameters in PHC, random salt, stable token hash, accounts/duplicate name 409, two device keys + revocation, session tokens hashed with expiry, `client_hash` idempotent insert, register/login/devices handlers (401 wrong password, 409 duplicate name, attestation without token 401), **B5.1** `GET /members`: 2 accounts → both, 2nd device → 2 rows, **revoked key disappears**, empty node → empty array, **B7 media** (`media.rs`, router via `tower::oneshot`): roundtrip upload→download with identical BLAKE3 hash and bytes, `413` over `max_upload_bytes`, `507` at account quota, **expiry → `404` and the file deleted** (lazy cleanup), `401` without session, `404` unknown id, `[media]` configuration (defaults when the section is absent, `dir` override), **B6 deletion** `deletion::evaluate` (own author ✓, foreign ✗, unknown target, cross-channel, lying about target kind, double erase via old hash → `TargetMissing` and via new hash → `AlreadyErased`), `visible_range` (tombstoned post gone from the view but not from the raw log, hide only for its author, erase action not repeated), **erase physically swaps bytes** (direct SQL on `raw`/`author`/`blind_hash`/position), reason stays, duplicate delete record idempotent, `GET /records/{hash}` content + 404 after erase, `GET /channels/{id}/records` with tombstone and per-reader hide |
| `node` (integration `tests/ws_sync.rs`) | **real server + 2 WS clients**: (a) A appends → B pushed within 2 s with identical final hash and verifiable stamp against `node_id`, (b) offline client with a watermark receives **exactly the missing** (2,3,4) and then silence, (c) duplicate append → identical `Ack`, 1 row in the log, (d) `Hello` proto 5..9 → `Reject` code 1, (e) **revoked key → `Reject` code 3** (before revocation the same one passed), unknown key likewise, **B6** tombstone removes the post from catch-up and the client above the target receives the tombstone, **another author's tombstone → `Reject` without allocating `node_seq`** (next record has seq 3), duplicate tombstone → `Ack` without a new row, erase removes content and keeps the reason (measured before/after on bytes from the store), client above the target receives the **erase action** with the hash from its cache, hide accepted from anyone and filtered in the view only for its author |
| `node` (integration `tests/cors_http.rs`, `tests/web_serving.rs`) | preflight with `authorization, content-type` → ACAO of the exact origin, foreign origin without ACAO, 404/401 with ACAO, WS 101/101/101/403, proof that `[http]` is really read; web serving: root → index.html no-cache, stable asset with bytes + no-cache, content-hashed asset immutable, SPA fallback, API precedence, traversal 404 with a marker outside the root, disabled `[web]` = original behaviour, mount `/app` |

The ignored test `dump_golden_vectors` does not assert — it prints values for
review and independent verification.

Verified full run at this snapshot (2026-12-15, commit `095f08f`):
**2726 passed / 0 failed / 8 ignored**.

## License

The backend is under the [FSL 1.1](https://fsl.software/) license — Functional
Source License, Version 1.1, ALv2 Future License (short `FSL-1.1-ALv2`, future
license Apache-2.0). Full text: [LICENSE.md](../LICENSE.md).

What that means in plain words:

- **freely** download, build, modify and operate — for yourself, your family,
  your club, your school and **your company for its own needs**;
- you may **not** turn it into a **competing paid service** (for example
  selling hosted MyHood nodes to third parties);
- every release automatically becomes the free **Apache-2.0** license
  **2 years after publication** (that is a built-in part of FSL 1.1, not our
  clause).

In English: you may use, build, modify and run this backend for yourself, your
family, your club or your own company at no cost; you may not offer it to
others as a competing commercial product or service. Every release becomes
Apache-2.0 on its second anniversary.

- Third-party contributions are accepted **only with a signed contributor
  license agreement (CLA)**, so the project owner can also handle them in
  future licensing.
- `THIRD_PARTY_NOTICES.md` in the repository root lists the licenses of all
  third-party libraries and reproduces their texts. All direct dependencies
  are permissive (MIT / Apache-2.0 / BSD / ISC / BlueOak / public domain), so
  they are compatible with FSL.
- The `core` and `node` crates of this workspace are **not published** to
  crates.io (`publish = false`); distribution is from sources or from node
  binaries.