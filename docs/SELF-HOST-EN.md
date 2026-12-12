# MyHood — Self-Host Guide (English)

Slovak version: [SELF-HOST-SK.md](SELF-HOST-SK.md)

This guide describes how to run your own MyHood (MyHoodSocialNetwork) node
with Docker Compose. The node is a single binary (`myhsn-node`) that stores
everything in a local SQLite database under its data directory — your
community's data stays on your machine.

> **Release assets**: the node image/binary and the web build (zip) are
> published as **GitHub Releases** assets of the public repository
> `KEEPEE/myhoodsocialnetwork-backend`
> (<https://github.com/KEEPEE/myhoodsocialnetwork-backend/releases>).
> Until a release exists you can build the image yourself from this
> repository (section *Install*, step 1, option B).

---

## Quick start: a node for your family

> A section for people who want a node **for themselves, their family and
> close ones** on their own server — web included. This section walks you
> from zero to a working node in ~30 minutes (the first start additionally
> builds the node program — from ~2 minutes up to 10–30 minutes depending
> on the machine). The remaining chapters of this
> guide cover detailed setup (nginx/traefik, restore, upgrade).

**What you will need:**

- a Linux computer or mini server (or a cheap VPS) — at least ~2 GB free
  RAM and ~1 GB of disk;
- a domain or a free DuckDNS-style address (all examples use
  `myhood.example.com` — substitute your own);
- ports **80 and 443** open on the server (if the server sits behind a
  router, forward them there);
- Docker — you install it in step K1.

### K1. Install Docker

The official script (run as root, or prefix each command with `sudo`):

```bash
curl -fsSL https://get.docker.com | sh
```

Check that Docker and compose work:

```bash
docker compose version
```

You will see a version, e.g. `Docker Compose version v2.x`.

### K2. Get the files (no git needed)

**Option A — commands (server without a browser):**

```bash
sudo apt install -y unzip curl
cd ~
curl -L -o myhood.zip https://github.com/KEEPEE/myhoodsocialnetwork-backend/archive/refs/heads/main.zip
unzip myhood.zip
mv myhoodsocialnetwork-backend-main myhood
cd myhood
```

**Option B — browser:** open `https://github.com/KEEPEE/myhoodsocialnetwork-backend`
→ green **Code → Download ZIP** button (the file is named
`myhoodsocialnetwork-backend-main.zip`), unzip it and rename the folder
`myhoodsocialnetwork-backend-main` to `myhood`.

**Web file** (both options): on the repository page open **Releases**, pick
the latest release and in **Assets** find `myhood-web-<version>.zip` —
right-click it (long-press on mobile) → **Copy link address**, and paste
the link after `-o web.zip`:

```bash
curl -L -o web.zip <link-from-releases>
mkdir -p web
unzip -o web.zip -d web
ls web/index.html   # must exist
```

### K3. Configure — your node, your rules

```bash
cp config/node.selfhost.example.toml config/node.selfhost.toml
```

Open `config/node.selfhost.toml` in any editor:

1. In the `[http]` section change the address to yours (exactly as you
   will open the web, no trailing slash):

   ```toml
   allowed_origins = [
       "https://myhood.example.com",
   ]
   ```

2. The `[auth]` section is NOT in the example file (it only appears in
   comments) — **append the whole `[auth]` block at the END of the file**
   (not in the middle, not inside a comment):

   ```toml
   [auth]
   # New accounts only with an invite (the node becomes a private community):
   registration_policy = "invite_only"
   # The account with this name becomes the FIRST admin — in step K5 you
   # register under this name:
   bootstrap_admin = "admin"
   ```

Leave the rest of the file as is — the `[web]` section is already set up.
Note: even on an `invite_only` node the first admin candidate always gets
through (otherwise nobody could ever unlock it) — that is why in step K5
you register first.

### K4. HTTPS the easy way with Caddy

Caddy obtains a free certificate (Let's Encrypt) on its own and renews it;
it handles the WebSocket live sync without any extra configuration. The
certificate needs your domain to point at the server (and port 80 to be
open) — you solve both now:

1. **Point the domain at the server:** in your domain's DNS (or in
   DuckDNS) create an **A** record `myhood.example.com` → your server's IP
   address. Wait a few minutes for the record to propagate.
2. **Open ports 80 and 443** — forward them (port forward) to the server
   in your router.
3. In the `myhood` folder create a file named `Caddyfile` (no extension):

   ```
   myhood.example.com {
       reverse_proxy node:8123
   }
   ```

4. Next to it create `docker-compose.override.yml`. Docker Compose merges
   it with the original `docker-compose.yml` automatically, so you never
   edit the shipped file and your changes survive an update (step K9):

   ```yaml
   services:
     caddy:
       image: caddy:2
       ports:
         - "80:80"
         - "443:443"
       volumes:
         - ./Caddyfile:/etc/caddy/Caddyfile:ro
         - caddy-data:/data
         - caddy-config:/config
       depends_on:
         - node

   volumes:
     caddy-data:
     caddy-config:
   ```

5. **Do NOT forward port 8123** in your router — the node is then
   reachable from outside only through Caddy (HTTPS). Do not modify the
   original `docker-compose.yml`: an update would overwrite your change
   (step K9).
6. On a machine where another MyHood node already runs (container-name or
   port-8123 collision), use an isolated project: run every compose
   command (K5–K9) with `-p <name>` (e.g. `docker compose -p myfamily
   up -d --build`) and override the host port in `docker-compose.override.yml`
   via `!reset` (without it compose merges the port lists and also binds
   the base port 8123); the K8 backup volume is then named
   `<name>_myhsn-data`.

### K5. Start and register

```bash
docker compose up -d --build
```

**The first start builds the node program** (Docker downloads the
compiler and assembles the binary) — depending on the machine this takes
from ~2 minutes up to 10–30 minutes; later starts are instant. Watch the
progress with `docker compose logs -f node`.

When the log shows the node running, check:

```bash
curl http://localhost:8123/healthz
```

You will see the node health string. Open
`https://myhood.example.com` in your browser — on the first request Caddy
obtains the certificate (may take a few seconds). Register under the name
from step K3 (`admin`) — that account becomes the admin of your community.

### K6. Invite your family

Log in to the app (or web) as admin and go to **Settings → Server
settings → the "Invite people" section** → **Create invite** →
**Copy token**. The token is shown only once — send it to your family as a
message. They open the web or the app and, when registering, enter the
token into the **"Invite" field** (the field appears because the node is a
private community); done. You can create more invites any time
(single-use).

### K7. Connect the Android/Windows app

From the **Releases** section download the Android app (`app-release.apk`)
or the Windows build (`myhood-windows-<version>.zip`). In the app add a
node and enter its address:

```
https://myhood.example.com
```

### K8. Backup — one command

All community data (accounts, messages, media) lives in one Docker volume.
A backup is one command — run it in the `myhood` folder (the node stops
for a few seconds and starts again):

```bash
docker compose stop node && \
docker run --rm -v myhood_myhsn-data:/data -v "$PWD:/backup" \
    debian:bookworm-slim \
    tar czf /backup/myhood-data-$(date +%F).tar.gz -C /data . && \
docker compose start node
```

If you named the `myhood` folder differently, adjust the volume name per
`docker volume ls` — the one ending in `myhsn-data`. Keep backups off this
server (they contain all community data).

### K9. Update

**Always back up before updating** (step K8). Then download the fresh
files with `unzip -o` (so it does not ask about every file) and copy them
over the old folder — your own files (`config/node.selfhost.toml`,
`Caddyfile`, `docker-compose.override.yml`, `web/`) are not in the ZIPs,
so they stay untouched:

```bash
cd ~
curl -L -o myhood-new.zip https://github.com/KEEPEE/myhoodsocialnetwork-backend/archive/refs/heads/main.zip
unzip -o myhood-new.zip
cp -r myhoodsocialnetwork-backend-main/. myhood/
curl -L -o web-new.zip <link-from-releases>
unzip -o web-new.zip -d myhood/web
```

Then run in the `myhood` folder:

```bash
docker compose up -d --build
```

The node applies data migrations automatically at start. Verify:
`curl https://myhood.example.com/healthz` and open the web — everything
should work as before.

---

## 1. Install

### 1.1 Prerequisites

- Linux host with Docker Engine ≥ 20.10 and the Docker Compose plugin
  (`docker compose version`).
- ~1 GB disk for the image + your data; a few hundred MB RAM is enough for
  a small community.
- Outbound HTTPS from the host (only needed if you use `[calls]
  mode = "managed"`, where the node downloads the LiveKit SFU addon).

### 1.2 Get the files

**Option A — from a GitHub Release (recommended once releases exist):**

1. Download the release assets for the version you want from
   <https://github.com/KEEPEE/myhoodsocialnetwork-backend/releases>:
   - the web build zip (the `myhood-web-*.zip` asset), e.g.
     `myhood-web-<version>.zip`;
   - optionally the node image archive (`docker load` it) instead of
     building locally.
2. Create a project directory, e.g. `myhood/`, and place `docker-compose.yml`
   (from this repo or the release) inside it.

**Option B — build from source:**

```bash
git clone https://github.com/KEEPEE/myhoodsocialnetwork-backend.git
cd myhoodsocialnetwork-backend
git checkout <release-tag-or-branch>
```

### 1.3 Configure

```bash
cp config/node.selfhost.example.toml config/node.selfhost.toml
```

Edit `config/node.selfhost.toml`:

- `[http] allowed_origins` — the public origin(s) of your deployment, e.g.
  `https://myhood.example.com`. Same-origin web + API needs no extra entry.
- The example config contains **no secrets by design** — the node has no
  password/token config keys; user accounts register per `[auth]
  registration_policy` (default `open`; set `invite_only` or
  `bootstrap_admin` for a private community — see `config/node.toml` for the
  full documented sample).

### 1.4 Web UI

Extract the web build zip so that `index.html` sits directly in `./web`:

```bash
mkdir -p web
unzip myhood-web-<version>.zip -d web
ls web/index.html   # must exist
```

The node serves `./web` when `[web] root` is set (node ≥ MYHSN-147); the
shipped compose file mounts it at `/srv/myhsn-web`.

### 1.5 Start

```bash
docker compose up -d          # builds the image on first run
docker compose logs -f node   # watch the startup log
```

Verify:

```bash
curl http://localhost:8123/healthz
```

You should see the node's health string. Open `http://<host>:8123/` in a
browser for the web UI (locally) — in production use the HTTPS origin from
section 2.

---

## 2. HTTPS via reverse proxy

Browsers and mobile clients should talk to the node over **HTTPS/WSS**.
The node itself serves plain HTTP; terminate TLS in a reverse proxy and
forward **including WebSocket upgrade** — the sync channel is a WebSocket
and a proxy that does not upgrade it will silently break live sync.

### 2.1 nginx

```nginx
server {
    listen 443 ssl;
    http2 on;
    server_name myhood.example.com;

    ssl_certificate     /etc/letsencrypt/live/myhood.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/myhood.example.com/privkey.pem;

    # WebSocket upgrade headers — REQUIRED for the sync channel (WSS).
    map $http_upgrade $connection_upgrade {
        default upgrade;
        ''      close;
    }

    location / {
        proxy_pass http://127.0.0.1:8123;
        proxy_http_version 1.1;
        proxy_set_header Upgrade    $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host       $host;
        proxy_set_header X-Real-IP  $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;

        # Sync sessions can be long-lived; do not cut them after 60 s.
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}

server {
    listen 80;
    server_name myhood.example.com;
    return 301 https://$host$request_uri;
}
```

Then restrict direct access to the node: in `docker-compose.yml` change the
port mapping to `"127.0.0.1:8123:8123"`.

### 2.2 traefik

With Docker (labels) — put the node on an external network and let traefik
route it. TLS is typically handled by traefik's Let's Encrypt resolver;
WebSocket connections are proxied automatically once the service is routed:

```yaml
# add under the `node` service in docker-compose.yml:
    # networks:
    #   - proxy          # your traefik docker network (external)
    # labels:
    #   - "traefik.enable=true"
    #   - "traefik.http.routers.myhood.rule=Host(`myhood.example.com`)"
    #   - "traefik.http.routers.myhood.entrypoints=websecure"
    #   - "traefik.http.routers.myhood.tls.certresolver=letsencrypt"
    #   - "traefik.http.services.myhood.loadbalancer.server.port=8123"
```

Traefik upgrades WebSocket connections transparently — no extra router
configuration is needed beyond the rules above. If you run traefik outside
Docker (static nginx-style file provider), the equivalent file-provider
config:

```yaml
http:
  routers:
    myhood:
      rule: "Host(`myhood.example.com`)"
      entryPoints: ["websecure"]
      service: myhood
      tls:
        certResolver: letsencrypt
  services:
    myhood:
      loadBalancer:
        servers:
          - url: "http://127.0.0.1:8123"
```

### 2.3 Verify WSS

After the proxy is up, open the web UI over `https://` and confirm the sync
WebSocket connects (browser dev tools → Network → WS, a persistent
connection to `/…` with status 101). A 403 on the WS handshake usually means
the `Origin` is missing from `[http] allowed_origins` — same-origin behind
the proxy is accepted automatically, cross-origin must be listed.

---

## 3. Backup & restore

All state lives in the data volume (SQLite database + ephemeral media
blobs). Back the **volume** up, not the container.

### 3.1 Backup

The node uses SQLite in WAL mode; for a consistent copy either stop the
node briefly, or use the SQLite backup API. Simplest reliable method —
snapshot with the node stopped:

```bash
docker compose stop node
docker run --rm -v myhood_myhsn-data:/data -v "$PWD:/backup" \
    debian:bookworm-slim \
    tar czf /backup/myhood-data-$(date +%F).tar.gz -C /data .
docker compose start node
```

(Adjust `myhood_myhsn-data` to your compose project prefix:
`docker volume ls`.)

Copying the database file while the node is running is **not** recommended
(WAL mode; a torn copy is possible). Prefer the few seconds of downtime
above, or schedule it off-peak.

Keep backups off-host (rsync/restic/borg to another machine or object
storage). The backup contains all community data — treat it as sensitive.

### 3.2 Restore

```bash
docker compose down
docker volume rm myhood_myhsn-data          # or rename it as a safety copy
docker volume create myhood_myhsn-data
docker run --rm -v myhood_myhsn-data:/data -v "$PWD:/backup" \
    debian:bookworm-slim \
    tar xzf /backup/myhood-data-<date>.tar.gz -C /data
docker compose up -d
```

The node applies any pending schema migrations on startup automatically
(see section 4 for upgrade notes), so restoring an older backup onto a
newer image is normally fine.

---

## 4. Upgrade

1. **Back up first** (section 3.1).
2. Pull the new image / check out the new release tag:
   ```bash
   docker compose pull        # if you use a published image, or:
   git pull && docker compose build   # when building locally
   ```
3. Replace the web build: extract the new web zip over `./web`:
   ```bash
   rm -rf web && mkdir web && unzip myhood-web-<new-version>.zip -d web
   ```
   Keep node image and web build at the **same release version** — they are
   released together.
4. Restart:
   ```bash
   docker compose up -d
   ```
5. Migrations: the node runs SQLite schema migrations automatically at
   startup; no manual step is expected. Check the log for migration lines:
   ```bash
   docker compose logs node | grep -i migrat
   ```
6. Verify: `curl https://myhood.example.com/healthz` and open the web UI.

If something goes wrong, stop the stack and restore the backup from step 1
(section 3.2) — you are then back on the previous version.

---

## Troubleshooting

| Symptom | Likely cause / fix |
| --- | --- |
| Node exits with code 78 at startup | Invalid TOML config — the log prints the file and error. |
| WS handshake 403 in the browser | Origin not in `[http] allowed_origins` (section 2.3). |
| Web UI shows API errors from another origin | Same as above; same-origin setups need no entry. |
| `docker compose up` fails: config file missing | Create `config/node.selfhost.toml` (section 1.3). |
| Port already in use | Change the host side of the port mapping in `docker-compose.yml`. |