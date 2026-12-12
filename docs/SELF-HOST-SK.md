# MyHood — Prevádzka vlastného uzla (Slovak)

Anglická verzia: [SELF-HOST-EN.md](SELF-HOST-EN.md)

Tento návod popisuje, ako prevádzkovať vlastný uzol MyHood
(MyHoodSocialNetwork) cez Docker Compose. Uzol je jedna binárka
(`myhsn-node`), ktorá uchováva všetky dáta v miestnej SQLite databáze v
adresári dát uzla — dáta komunity zostávajú na vašom stroji.

> **Release assety**: obraz uzlu/binárka a web build (zip) sa vydávajú ako
> assety **GitHub Releases** verejného repozitára
> `KEEPEE/myhoodsocialnetwork-backend`
> (<https://github.com/KEEPEE/myhoodsocialnetwork-backend/releases>).
> Kým release neexistuje, môžete si obraz poskladať sami z tohto
> repozitára (inštalácia, bod 1, možnosť B).

---

## Rýchly štart: uzol pre rodinu

> Sekcia pre ľudí, ktorí chcú uzol **pre seba, rodinu a blízkych** na
> vlastnom serveri — aj s webom. Táto sekcia ťa prevedie od nuly po
> funkčný uzol za ~30 minút (prvé spustenie navyše zostaví program uzla —
> podľa stroja od ~2 minút do 10–30 minút). Ostatné kapitoly tohto návodu sú pre podrobné nastavenie
> (nginx/traefik, obnova, upgrade).

**Čo budeš potrebovať:**

- linuxový počítač alebo mini server (alebo lacný VPS) — aspoň ~2 GB voľnej
  RAM a ~1 GB disku;
- doménu alebo bezplatnú adresu typu DuckDNS (vo všetkých príkladoch
  používame `myhood.example.com` — dosaď svoju);
- otvorené porty **80 a 443** na serveri (ak je server za routerom,
  presmeruj ich tam);
- Docker — nainštaluješ si ho v kroku K1.

### K1. Inštalácia Dockeru

Oficiálny skript (spusti ako root, alebo pred každým spustením `sudo`):

```bash
curl -fsSL https://get.docker.com | sh
```

Skontroluj, že Docker aj compose fungujú:

```bash
docker compose version
```

Uvidíš verziu, napr. `Docker Compose version v2.x`.

### K2. Sťahovanie súborov (git nepotrebuješ)

**Varianta A — príkazy (server bez prehliadača):**

```bash
sudo apt install -y unzip curl
cd ~
curl -L -o myhood.zip https://github.com/KEEPEE/myhoodsocialnetwork-backend/archive/refs/heads/main.zip
unzip myhood.zip
mv myhoodsocialnetwork-backend-main myhood
cd myhood
```

**Varianta B — prehliadač:** otvor `https://github.com/KEEPEE/myhoodsocialnetwork-backend`
→ zelené tlačidlo **Code → Download ZIP** (súbor sa volá
`myhoodsocialnetwork-backend-main.zip`), rozbaľ a priečinok
`myhoodsocialnetwork-backend-main` premenuj na `myhood`.

**Web súbor** (obe varianty): na stránke repozitára otvor sekciu
**Releases**, vyber najnovší release a v časti **Assets** nájdi
`myhood-web-<verzia>.zip` — klikni naň pravým tlačidlom (na mobile
podrž prst) → **Copy link address**, a odkaz vlož za `-o web.zip`:

```bash
curl -L -o web.zip <odkaz-z-releases>
mkdir -p web
unzip -o web.zip -d web
ls web/index.html   # musí existovať
```

### K3. Konfigurácia — tvoj uzol, tvoje pravidlá

```bash
cp config/node.selfhost.example.toml config/node.selfhost.toml
```

Otvor `config/node.selfhost.toml` v ľubovoľnom editore:

1. V sekcii `[http]` zmeň adresu na svoju (presne tak, ako budeš web
   otvárať, bez lomčky na konci):

   ```toml
   allowed_origins = [
       "https://myhood.example.com",
   ]
   ```

2. Sekcia `[auth]` v ukážkovom súbore **nie je** (vyskytuje sa len v
   komentároch) — **celý blok `[auth]` pridaj na KONIEC súboru**
   (nie doprostred a nie do komentára):

   ```toml
   [auth]
   # Nové účty len s pozvánkou (uzol bude súkromná komunita):
   registration_policy = "invite_only"
   # Účet s týmto menom sa stane prvým adminom — v kroku K5 sa pod ním
   # zaregistruješ:
   bootstrap_admin = "admin"
   ```

Zvyšok súboru nechaj tak, ako je — sekcia `[web]` je už nastavená.
Poznámka: aj keď je uzol `invite_only`, prvý kandidát o admina prejde
vždy (inak by ho nikto neodomykal) — v kroku K5 sa preto registruješ ako
prvý.

### K4. HTTPS najjednoduchšie cez Caddy

Caddy si sám obstará bezplatný certifikát (Let's Encrypt) a bude ho
obnovovať; WebSocket živého syncu zvládne bez akéhokoľvek ďalšieho
nastavenia. Certifikát potrebuje, aby tvoja doména smerovala na server (a
port 80 bol otvorený) — oboje vyriešis teraz:

1. **Nameruj doménu na server:** v DNS svojej domény (alebo v DuckDNS)
   vytvor záznam typu **A** `myhood.example.com` → IP adresa tvojho
   servera. Počkaj pár minút, kým sa záznam šíri.
2. **Otvor porty 80 a 443** — v routeri ich presmeruj (port forward) na
   server.
3. V adresári `myhood` vytvor súbor `Caddyfile` (bez prípony):

   ```
   myhood.example.com {
       reverse_proxy node:8123
   }
   ```

4. Vedľa neho vytvor súbor `docker-compose.override.yml`. Docker Compose
   ho automaticky zlúči s pôvodným `docker-compose.yml`, takže originálny
   súbor neupravuješ a pri aktualizácii (krok K9) sa tvoje úpravy
   zachovajú:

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

5. Port **8123 do routera nepresmerúvaj** — von bude uzol dostupný len
   cez Caddy (HTTPS). Pôvodný `docker-compose.yml` nemodifikuj: pri
   aktualizácii by sa tvoja úprava prepísala (krok K9).
6. Na stroji, kde už beží iný MyHood uzol (kolízia názvu kontajnera alebo
   portu 8123), použij izolovaný projekt: všetky compose príkazy (K5–K9)
   spúšťaj s `-p <meno>` (napr. `docker compose -p myrodina up -d --build`)
   a iný host port v `docker-compose.override.yml` prepíš cez `!reset`
   (compose bez neho zlučuje zoznamy portov a priradí aj base port 8123);
   meno volume zálohy z K8 sa potom volá `<meno>_myhsn-data`.

### K5. Štart a registrácia

```bash
docker compose up -d --build
```

**Prvé spustenie zostaví program uzla** (Docker sťahuje kompilátor a
skladá binárku) — podľa stroja to trvá od ~2 minút do 10–30 minút;
ďalšie štarty sú okamžité. Priebeh vidíš príkazom
`docker compose logs -f node`.

Keď log vypíše, že uzol beží, skontroluj:

```bash
curl http://localhost:8123/healthz
```

Uvidíš health string uzla. Otvor v prehliadači
`https://myhood.example.com` — pri prvej požiadavke Caddy obstará
certifikát (môže trvať pár sekúnd). Zaregistruj sa pod menom z kroku K3
(`admin`) — tento účet bude správcom tvojej komunity.

### K6. Pozvi rodinu

Prihlás sa do apky (alebo webu) ako správca a choď na
**Nastavenia → Nastavenia servera → sekcia „Pozývať ľudí"** →
**Vytvoriť pozvánku** → **Kopírovať token**. Token sa zobrazí len raz —
pošli ho rodine vo správe. Oni otvoria web alebo apku a pri registrácii
zadajú token do poľa **„Pozvánka"** (pole sa zobrazí, lebo je uzol
súkromná komunita); hotovo. Pozvánky vieš kedykoľvek vytvoriť znova
(jednorazové).

### K7. Pripoj Android/Windows apku

Zo sekcie **Releases** stiahni Android aplikáciu (`app-release.apk`) alebo
Windows verziu (`myhood-windows-<verzia>.zip`). V apke pridaj uzol a zadaj
jeho adresu:

```
https://myhood.example.com
```

### K8. Záloha — jeden príkaz

Všetky dáta komunity (účty, správy, médiá) sú v jednom Docker volume.
Záloha je jeden príkaz — spusti ho v adresári `myhood` (uzol na pár
sekúnd zastaneš a zase zapneš):

```bash
docker compose stop node && \
docker run --rm -v myhood_myhsn-data:/data -v "$PWD:/backup" \
    debian:bookworm-slim \
    tar czf /backup/myhood-data-$(date +%F).tar.gz -C /data . && \
docker compose start node
```

Ak si adresár `myhood` pomenoval inak, uprav meno volume podľa
`docker volume ls` — je to to, ktoré končí na `myhsn-data`. Zálohu uschovaj
mimo tohto servera (obsahuje všetky dáta komunity).

### K9. Aktualizácia

Pred aktualizáciou **vždy sprav zálohu** (krok K8). Potom stiahni čerstvé
súbory cez `unzip -o` (aby sa nepýtal na každý súbor) a prekopíruj ich cez
starý priečinok — tvoje vlastné súbory (`config/node.selfhost.toml`,
`Caddyfile`, `docker-compose.override.yml`, web/) v ZIP-och nie sú,
takže zostanú nedotknuté:

```bash
cd ~
curl -L -o myhood-new.zip https://github.com/KEEPEE/myhoodsocialnetwork-backend/archive/refs/heads/main.zip
unzip -o myhood-new.zip
cp -r myhoodsocialnetwork-backend-main/. myhood/
curl -L -o web-new.zip <odkaz-z-releases>
unzip -o web-new.zip -d myhood/web
```

Potom v adresári `myhood` spusti:

```bash
docker compose up -d --build
```

Uzol pri štarte automaticky aplikuje migrácie dát. Overenie:
`curl https://myhood.example.com/healthz` a otvor web — všetko by malo
fungovať ako predtým.

---

## 1. Inštalácia

### 1.1 Predpoklady

- Linux hostiteľ s Docker Engine ≥ 20.10 a pluginom Docker Compose
  (`docker compose version`).
- ~1 GB disku pre obraz + dáta; pre malú komunitu stačí niekoľko sto MB RAM.
- Prístup na HTTPS z hostiteľa (potrebný len pri `[calls] mode = "managed"`,
  keď uzol sťahuje doplnok LiveKit SFU).

### 1.2 Získanie súborov

**Možnosť A — z GitHub Releaseu (odporúčané, keď release existuje):**

1. Stiahnite release assety verzie, ktorú chcete, z
   <https://github.com/KEEPEE/myhoodsocialnetwork-backend/releases>:
   - web build zip (asset `myhood-web-*.zip`), napr.
     `myhood-web-<verzia>.zip`;
   - prípadne archivovaný obraz uzla (`docker load` namiesto lokálneho
     buildu).
2. Vytvorte si adresár projektu, napr. `myhood/`, a vložte do neho
   `docker-compose.yml` (z tohto repozitára alebo z releaseu).

**Možnosť B — build zo zdrojáku:**

```bash
git clone https://github.com/KEEPEE/myhoodsocialnetwork-backend.git
cd myhoodsocialnetwork-backend
git checkout <release-tag-alebo-branch>
```

### 1.3 Konfigurácia

```bash
cp config/node.selfhost.example.toml config/node.selfhost.toml
```

Upravte `config/node.selfhost.toml`:

- `[http] allowed_origins` — verejná origin adresa nasadenia, napr.
  `https://myhood.example.com`. Same-origin web + API (bežné nasadenie za
  reverzným proxy) nepotrebuje žiadny ďalší záznam.
- Example konfigurácia **žiadne tajomstvá neobsahuje** — uzol nemá
  konfiguráčné kľúče pre heslá/tokeny; účty sa registrujú podľa
  `[auth] registration_policy` (default `open`; pre súkromnú komunitu zvážte
  `invite_only` alebo `bootstrap_admin` — plný zdokumentovaný vzor je v
  `config/node.toml`).

### 1.4 Web UI

Rozbaľte web build zip tak, aby `index.html` ležal priamo v `./web`:

```bash
mkdir -p web
unzip myhood-web-<verzia>.zip -d web
ls web/index.html   # musí existovať
```

Uzol servíruje `./web`, keď je nastavené `[web] root` (uzol ≥ MYHSN-147);
súčasné compose file ho mountuje ako `/srv/myhsn-web`.

### 1.5 Štart

```bash
docker compose up -d          # pri prvom spustení obraz poskladá
docker compose logs -f node   # sledujte štartovací log
```

Overenie:

```bash
curl http://localhost:8123/healthz
```

Máte vidieť health string uzla. Otvorte `http://<host>:8123/` v prehliadači
(lokálne) — vo produkcii použite HTTPS origin z kapitoly 2.

---

## 2. HTTPS cez reverse proxy

Prehliadače aj mobilní klienti by mali hovoriť s uzlom cez **HTTPS/WSS**.
Uzol beží bež HTML/HTTP; TLS ukončite v reverse proxy a
presmerovávajte **vrátane WebSocket upgrade** — sync kanál je WebSocket a proxy,
ktorá upgrade nepodporí, ticho zobere živý sync.

### 2.1 nginx

```nginx
server {
    listen 443 ssl;
    http2 on;
    server_name myhood.example.com;

    ssl_certificate     /etc/letsencrypt/live/myhood.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/myhood.example.com/privkey.pem;

    # WebSocket upgrade hlavičky — POVINNÉ pre sync kanál (WSS).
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

        # Sync relácie môžu trvať dlho; neorezávajte ich po 60 s.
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

Potom obmedzte priamy prístup k uzlu: v `docker-compose.yml` zmeňte mapovanie
portu na `"127.0.0.1:8123:8123"`, aby bol uzol dostupný len lokálne.

### 2.2 traefik

Pri behu v Dokeri (labels) — dajte uzol na externú docker sieť a nechajte
traefik ho routovať; TLS typicky obstaráva traefikov Let's Encrypt resolver,
WebSocket spoje sa routujú automaticky:

```yaml
# pridajte pod service `node` v docker-compose.yml:
    # networks:
    #   - proxy          # vaša traefik docker sieť (external)
    # labels:
    #   - "traefik.enable=true"
    #   - "traefik.http.routers.myhood.rule=Host(`myhood.example.com`)"
    #   - "traefik.http.routers.myhood.entrypoints=websecure"
    #   - "traefik.http.routers.myhood.tls.certresolver=letsencrypt"
    #   - "traefik.http.services.myhood.loadbalancer.server.port=8123"
```

Traefik transparentne upgrade-uje WebSocket spoje — žiadna ďalšia
konfigurácia routera okrem pravidiel vyššie nie je potrebná. Ak beží
traefik mimo Dokeru (file provider), ekvivalent:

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

### 2.3 Overenie WSS

Po nastavení proxy otvorte web UI cez `https://` a overte, že sync WebSocket
nadviaže spojenie (browser dev tools → Network → WS, trvalé spojenie so
statusom 101). WS handshake s 403 zvyčajne znamená, že `Origin` chýba v
`[http] allowed_origins` — same-origin za proxy sa prijme automaticky,
cross-origin treba vypísať.

---

## 3. Záloha a obnova

Všetok stav je v dátovom volume (SQLite databáza + pominuteľné media
bloby). Zálohujte **volume**, nie kontajner.

### 3.1 Záloha

Uzol používa SQLite v WAL režime; pre konzistentnú kópiu buď uzol krátko
zastavte, alebo použite SQLite backup API. Najjednoduchšia spoľahlivá
metóda — snapshot so zastaveným uzlom:

```bash
docker compose stop node
docker run --rm -v myhood_myhsn-data:/data -v "$PWD:/backup" \
    debian:bookworm-slim \
    tar czf /backup/myhood-data-$(date +%F).tar.gz -C /data .
docker compose start node
```

(Úprav `myhood_myhsn-data` podľa vášho compose project prefixu: `docker
volume ls`.)

Kopírovať databázový súbor za behu uzla sa **neodporúča** (WAL režim; možná
je roztrhnutá kópia). Uprednostnite pár sekúnd downtime vyššie, alebo to
naplánujte mimo špičky.

Zálohy uschovávajte mimo hostiteľa (rsync/restic/borg na iný stroj alebo do
object storage). Záloha obsahuje všetky dáta komunity — zaobchádzajte s ňou
ako s citlivými dátami.

### 3.2 Obnova

```bash
docker compose down
docker volume rm myhood_myhsn-data          # alebo ho premenujte poistenú kópiu
docker volume create myhood_myhsn-data
docker run --rm -v myhood_myhsn-data:/data -v "$PWD:/backup" \
    debian:bookworm-slim \
    tar xzf /backup/myhood-data-<dátum>.tar.gz -C /data
docker compose up -d
```

Uzol pri štarte automaticky aplikuje prípadné schema migrácie (pozri kap. 4
pre upgrade poznámky), takže obnova staršej zálohy na novší obraz je
normálne v poriadku.

---

## 4. Upgrade

1. **Najprv záloha** (kap. 3.1).
2. Stiahnite nový obraz / prepnite na nový release tag:
   ```bash
   docker compose pull        # ak používate publikovaný obraz, alebo:
   git pull && docker compose build   # pri lokálnom builde
   ```
3. Vymeňte web build: rozbaľte nový web zip cez `./web`:
   ```bash
   rm -rf web && mkdir web && unzip myhood-web-<nová-verzia>.zip -d web
   ```
   Nechajte obraz uzla a web build v **rovnakej release verzii** — vydávajú
   sa spolu.
4. Reštart:
   ```bash
   docker compose up -d
   ```
5. Migrácie: uzol spúšťa SQLite schema migrácie automaticky pri štarte;
   manuálny krok sa neočakáva. Skontrolujte log pre migracie:
   ```bash
   docker compose logs node | grep -i migrat
   ```
6. Overenie: `curl https://myhood.example.com/healthz` a otvorte web UI.

Ak sa niečo pokazí, zastavte stack a obnovte zálohu z bodu 1 (kap. 3.2) —
ste späť na predchádzajúcej verzii.

---

## Riešenie problémov

| Príznak | Pravdepodobná príčina / riešenie |
| --- | --- |
| Uzol pri štarte končí s kódom 78 | Neplatné TOML konfigurácie — log vypíše súbor a chybu. |
| WS handshake 403 v prehliadači | Origin chýba v `[http] allowed_origins` (kap. 2.3). |
| Web UI hlási API errors z iného originu | Rovnaké ako vyššie; same-origin nasadenie potrebuje žiadny záznam. |
| `docker compose up` zlyhá: chýba config súbor | Vytvorte `config/node.selfhost.toml` (kap. 1.3). |
| Port už je obsadený | Zmeňte hostskú stranu mapovania portu v `docker-compose.yml`. |