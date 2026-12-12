# MMEX fixtures (F19.0 — WI 216, epic WI 8, spec: wiki doc 1019 §7)

Adresár fixtúr formátu MMEX (`.mmb`/`.emb`) pre import/export (F19).
Cieľová cesta specu je `services/myhoodsocialnetwork_backend/tests/fixtures/mmex/`;
v tomto repozitári je koreňom služby priamo repozitár a integračné testy Rustu
žijú v `crates/node/tests/`, preto fixtúry ležia tu. Časť cesty `mmex/` je zámer
(stráž `clean-room` v CI vylučuje cesty s „mmex“ v názve — fixtúry sú **dáta**,
nie kód MMEX, D-104: kód MMEX sa čítať nesmie, `tables.sql` sa nekopíruje).

## Úprimnosť (doslovne, pravidlo WI 216)

- Každý súbor so statusom `present` v `manifest.json` **bez pola `origin`**
  vyrobil **sám MMEX**
  (oficiálny release binárny build z GitHub releases, nie ručne písaný SQLite)
  v **MMEX lab hosti** — kontajner `mmex-lab`, MMEX pod Xvfb,
  ovládaný cez xdotool, každý krok overený screenshotom. Runbook: wiki dokument
  „MMEX lab — ako vyrobiť testovacie databázy“.
- **Výnimka (WI 374):** dva súbory majú `origin: wi374-clean-room-synthetic`
  (`legacy_splits_v1.5.mmb`, `parentid_subcateg_v1.6.mmb`). Nevyrobil ich
  MMEX — napísal ich clean-room writer tohto repa (rusqlite) a ich
  `CREATE TABLE` príkazy sú DOSLOVNÉ DDL odčítané z `sqlite_master`
  existujúcich §7 fixtúr. Kód MMEX (GPL) sa nečítal (D-104). Nemajú
  `expected.json`: ich pravdu viaže menovitá asercia v
  `crates/node/tests/finance_wi369_mmex_fixture_parity.rs`, nie MMEX report.
  Existujú preto, lebo §7 fixtúry nedokazujú dve vetvy importu — legacy
  vetvu splitov a PARENTID vetvu `SUBCATEGID` (WI 374).
- Hodnoty v `*.expected.json` sú **odčítané z MMEX** (Account View, report
  Categories > Summary, Dashboard, dialóg importu) — nie vypočítané nami.
  Pole `read_from` v každom súbore hovorí, odkiaľ presne.
- `android.mmb` je stále **slot** s doslovným dôvodom a otázkou pre ownera.
  Falošnú fixtúru nevyrábame.
- `full_v19.mmb` (WI 216, 2026-12-02): čo sa v GUI MMEX 1.9.4 urobiť nedalo,
  je s presným dôvodom v poli `omitted` súboru `full_v19.expected.json`.
  Prílohy (priečinok `%DATABASE%/MMEX_full_v19_Attachments`) sú v
  `full_v19.attachments.zip`. Pozor: 2 plány majú Autorepeat = Automated —
  fixtúru otváraj len na čítanie, MMEX by ich pri otvorení mohol zaúčtovať.

## Stav fixtúr

| súbor | stav | vyrobil | `user_version` | `DATAVERSION` | veľkosť |
|---|---|---|---|---|---|
| `min_v19.mmb` | present | MMEX 1.9.4 (.deb, Ubuntu 24.04) | 21 | 3 | 278 528 B |
| `full_v19.mmb` | present | MMEX 1.9.4 (.deb, Ubuntu 24.04), ručne v GUI | 21 | 3 | 278 528 B |
| `legacy_v1.6.mmb` | present | MMEX 1.6.4 (.deb, Ubuntu 22.04) | 18 | 3 | 253 952 B |
| `legacy_v1.5.mmb` | present | MMEX 1.5.21 (.deb, Ubuntu 22.04) — má `SUBCATEGORY_V1` | 7 | 3 | 262 144 B |
| `legacy_splits_v1.5.mmb` | present | **clean-room writer tohto repa (rusqlite), NIE MMEX** — WI 374 | 7 | 3 | 65 536 B |
| `parentid_subcateg_v1.6.mmb` | present | **clean-room writer tohto repa (rusqlite), NIE MMEX** — WI 374 | 18 | 3 | 57 344 B |
| `shares_v1_18.mmb` | present | MMEX 1.8.1 win64 portable pod Wine | 19 | 3 | 278 528 B |
| `shares_v1_18_upgraded_1_9_4.mmb` | present | tá istá DB otvorená v MMEX 1.9.4 | 21 | 3 | 278 528 B |
| `big_50k.mmb` | present | MMEX 1.9.4, CSV import 50 000 riadkov | 21 | 3 | 9 510 912 B |
| `encrypted.emb` | present | MMEX 1.9.4, Save As → Encrypted (.emb) z `min_v19` | — | — | 278 528 B |
| `android.mmb` | **slot** | — | — | — | — |

## Zistenia z reálnych súborov (doc 1019 §2 „⚠ overiť“)

- Smerodajná verzia schémy je **`PRAGMA user_version`** (1.5.21 → 7, 1.6.4 → 18,
  1.8.1 → 19, 1.9.4 → 21). `INFOTABLE_V1.DATAVERSION` je vo všetkých verziách `3`.
- Po upgrade v 1.9.4 zostáva `INFOTABLE_V1.MMEXVERSION` na pôvodnej hodnote (`1.8.1`).
- `SUBCATEGORY_V1` existuje v 1.5.21; **v 1.6.4 už nie** (podkategórie sú
  v `CATEGORY_V1`). Preto bod 3 („alebo staršia“) má aj `legacy_v1.5.mmb`.
- `.emb` z 1.9.4 nemá hlavičku plain SQLite; SQLite ho otvorí lenivo, ale prvý
  dotaz zlyhá („file is not a database“).
- V 1.9.4 sa share transakcia zo starého modelu nezapočíta do Categories Summary
  (iba bežný výdavok 30.00); účet typu Shares sa zobrazí ako súrodenec
  „Cash Ledger“ pod investičným účtom.
- V `shares_v1_18.mmb` (1.8.1) má share transakcia `TRANSCODE = Withdrawal`
  a zároveň nastavený `TOACCOUNTID` (príznak „Transfer“ v dialógu) — importér
  s tým musí počítať.
- **WI 374 (zmerané `PRAGMA table_info` / `count(*)` nad týmito súbormi):**
  stĺpec `SUBCATEGID` v `CHECKINGACCOUNT_V1` má z MMEX-om vyrobených fixtúr
  LEN `legacy_v1.5.mmb` — a tá je legacy model (`SUBCATEGORY_V1`), teda berie
  legacy vetvu. Riadok v `SPLITTRANSACTIONS_V1` má z MMEX-om vyrobených
  fixtúr LEN `full_v19.mmb`, a ten je PARENTID model bez `SUBCATEGID`.
  Obe vetvy importu — legacy vetvu splitov a PARENTID vetvu `SUBCATEGID` —
  preto žiadna §7 fixtúra nevolá; viažu ich až syntetické fixtúry WI 374.

## Vstupy

- `inputs/gen_big_50k_csv.py` — deterministický generátor CSV pre `big_50k`
  (naše syntetické dáta); MMEX ho importoval cez File → Import from → CSV File.
  CSV píše na **stdout** a nie je commitnutý — replay stráž (WI 520) ho
  nepokrýva, lebo generátor nevyrába žiadny commitnutý súbor: `big_50k.mmb`
  vyrobil MMEX importom tohto CSV a bez MMEX sa nedá replayovať.
- `inputs/legacy.csv` — 6 riadkov (Category + SubCategory) pre `legacy_v1.6`/`legacy_v1.5`.
- `inputs/gen_wi374_fixtures.py` — clean-room writer (python3 + sqlite3) dvoch
  syntetických fixtúr WI 374 (`legacy_splits_v1.5.mmb`,
  `parentid_subcateg_v1.6.mmb`). Skript nekopíruje žiadny cudzí zdroj:
  každé `CREATE TABLE` berie DOSLOVNE z `sqlite_master` fixtúr, ktoré tu
  už ležia. Je deterministický a jeho replay strážia (WI 520,
  `crates/node/tests/finance_wi520_fixture_replay_guard.rs`): replay sa
  rovná commitnutým súborom **byte-identicky okrem 4-bajtovej pečiatky
  verzie SQLite v hlavičke** (offset 96..100 — zapisuje ju knižnica
  prostredia, nie generátor; zmerané: commitnuté súbory napísala 3.45.1,
  obraz CI má 3.46.1, zvyšok súboru sa nelíši). Commitnuté bajty pinuje
  menovité sha256 v tom teste. Chýbajúci `python3` alebo generátor =
  zlyhanie testu, nie skip (rozhodnutie #6187).

## Pravidlá, ktoré testy strážia (`crates/node/tests/mmex_fixtures.rs`)

1. Každá fixtúra z §7 má v manifeste záznam; každý slot má `reason`
   a `question_for_owner`; súbor na disku a status sa musia rovnať.
2. Každá existujúca fixtúra sa otvorí **len na čítanie**, `PRAGMA integrity_check`
   = `ok` a verzia (`user_version`, `DATAVERSION`) sa rovná manifestu.
   `.emb` sa nesmie dať čítať ako plain SQLite.
3. `big_50k.mmb` v MR CI: len hlavička + `user_version` (`mr_ci = header_only`);
   plná kontrola je `#[ignore]` test `big_50k_full_integrity`.
4. Každý `expected.json` prejde validátorom (`expected.schema.json`): peniaze
   **integer minor units (i64), nikdy float** (D-35), `db_version` sedí s manifestom.
5. Checksumy MMEX-om vyrobených fixtúr sa **nepinujú** (znenie WI 216) —
   nedajú sa replayovať, pinovanie by nič nedokazovalo. Commitnuté bajty
   clean-room syntetík WI 374 pinované sú (WI 520, bod 8 nižšie).
6. Heslo k `encrypted.emb` je jednorazová testovacia hodnota a žije **len v teste**.
7. **(WI 374)** okrem fixtúr z §7 smie manifest obsahovať LEN menovité
   clean-room syntetické fixtúry (`SYNTHETIC_FIXTURES` v teste). Stráž
   `manifest_declares_synthetic_fixtures_as_not_mmex` viaže ich `origin`,
   `produced_by` s doslovným „NIE MMEX“, menovitý `generator` (musí
   existovať na diskoch, aby sa dal replayovať) a to, že **nemajú**
   `expected.json` — syntetická fixtúra nesmie tváriť pravdu odčítanú
   z MMEX reportov.
8. **(WI 520)** replay stráž clean-room syntetík —
   `crates/node/tests/finance_wi520_fixture_replay_guard.rs` (mimo tohto
   súboru, lebo nestrážia `mmex_fixtures.rs`): spustí
   `inputs/gen_wi374_fixtures.py` v dočasnom adresári (kópia generátora
   i jeho vstupov, reponesahuj) a porovná sha256 replayu s commitnutými
   súbormi; líšiť sa smú iba bajty pečiatky verzie SQLite (offset
   96..100). Commitnuté bajty oboch súborov pinuje menovitými sha256.
   Chýbajúci `python3` alebo generátor = **zlyhanie, nie skip**
   (rozhodnutie #6187).
