# WI 565 (MYHSN-98 medzera) — QIF/OFX fixtures

Adresár nesie fixtúry pre import/export QIF a OFX karty WI 565 (Jira MYHSN-98).
Dôvod adresára: akceptačné kritérium „správanie overiť na exporte z MMEX a z
bánk" doteraz overené nebolo, lebo fixtúry WI 346/WI 224/WI 228 boli syntetické
inline reťazce. Tieto súbory sú fixtúry **textových** formátov (QIF/OFX), nie
`.mmb` — v `fixtures/mmex/` ležia len MMEX databázy s manifestom (WI 216/369),
preto sem nepatria.

## Dôležité upozornenie (dokumentovaná schéma, nie reálny export)

Fixtúry zrkadlia **dokumentované schémy** formátov (QIF koreň / doc 1019 §6,
OFX 1.x SGML a OFX 2.x XML podla ofx.net), **nie** skutočné exporty:

- **Reálny export z MMEX desktop app** vyžaduje owner's Windows build VM
  (momentálne vypnutá). MMEX import/export QIF/OFX overujeme až na ňom.
- **Reálny export z konkrétnych bánk** platí taktiež — fixtúra `bank_ofx_export.ofx`
  je generická stredoeurópska banka podla verejnej špecifikácie OFX 2.x
  (FITID + MEMO + PAYEE konvencie, `BANKACCTFROM` s `BRANCHID`).
- Kód MMEX sa pri čítaní fixtúr nečítal (clean-room D-104): QIF a OFX sú
  verejné výmenné formáty; fixtúry stoja na dokumentácii, nie na GPL zdrojáku.
- **Nahradenie fixtúry reálnym exportom neskôr je fixture-only zmena** —
  testy `finance_wi565_qif_ofx_mmex_fixtures.rs` čítajú tieto súbory cez
  `include_str!` a netvrdia nič, čo by reálny export porušil (mená FITID,
  dátumy a sumy sú v assertions zafixované na tieto fixtúry — pri výmene za
  reálny export sa aktualizujú spolu s ním).

## Fixtúry

| Súbor | Čím je |
|---|---|
| `mmex_qif_export.qif` | QIF export v tvare MMEX (`!Type:Bank`, dáta `MM/DD/YYYY` — koreň QIF, záznamy `D/T/N/P/M/L` ukončené `^`). Pokrýva bežný výdaj, príjem s kategóriou `Príjem`, kategóriu s podkategóriou `Potraviny:Ovocie` a `N` (číslo dokladu — import ho len hlási v `not_imported`). |
| `mmex_qif_malformed.qif` | Ten istý tvar, ale dátumy v maske `DD.MM.YYYY` (vetva, akú MMEX v cz/sk locales exportuje podla miestneho nastavenia). Importér defaultuje `MM/DD/YYYY` → defaultná obálka odmietne menovito `qif_bad_date`; obálka s `date_format: "DD.MM.YYYY"` ho prijme. |
| `mmex_ofx_export.ofx` | OFX 1.x **SGML bez uzavieracích značiek** (authentický tvar, aký emitujú bankové exporty a libofx-based nástroje; parser WI 228 je plochý tokenizátor, prežíva oba tvary — exportér WI 236 tohto repa emituje hybrid s uzavieranými kontajnermi). Hlavička `OFXHEADER:100 / DATA:OFXSGML / VERSION:102` je tvar, ktorý emituje aj vlastný exportér repa. Tri `STMTTRN` s **FITID** — precvičujú FITID dedup (rovnaký FITID druhýkrát sa nezapíše). |
| `mmex_ofx_malformed.ofx` | Ten istý tvar, druhý `STMTTRN` **bez FITID** → menovitá chyba `ofx_missing_fitid` s číslom záznamu, zápis sa nezačne (atomicita). |
| `bank_ofx_export.ofx` | Banková varianta — **OFX 2.x XML** (uzavierané značky, `xmlns` ofx.net), generická stredoeurópska banka: `BANKACCTFROM` s `BANKID`/`BRANCHID`/`ACCTID`, `DTPOSTED`, FITID + MEMO + **PAYEE** konvencie, entity `&amp;` na overenie rozbalenia entít. Štvrtý záznam má **PAYEE bez NAME** — pinuje dokumentované správanie, že prázdne `NAME` sa neprepisuje hodnotou `PAYEE` a import príjemcu nekladie (`NAME`/`PAYEE`/`TRNTYPE` sa hlásia v `not_imported`). |

## Poznámky k schéme, ktoré testy pinujú

- **`!Type:`** — importér pozná uzavretú trojicu `Bank|Cash|CCard`
  (`QifType`). Akýkoľvek iný `!Type:` (vrátane `Tx`/`Cat`/`Xfor`, o ktorých
  hovorí karta 565) je menovitá chyba `qif_unsupported_type`
  (obálka `import_parse_failed`) — **žiadny nový kód sa nevymýšľa**.
- **OFX `NAME`/`PAYEE`/`TRNTYPE`** — import príjemcu nekladie a `TRNTYPE`
  nepoužíva ako filter (voľný údaj špecifikácie); prítomnosť sa hlási v
  `not_imported` (`payee_name`, `transaction_type`). `MEMO` ide do poznámky.
- **FITID dedup** — rovnaký FITID v inom súbore: `duplicate_fitid_skipped` +
  záznam `(record_no, fitid, reason: already_in_book)`; rovnaký súbor znova:
  pred-check FITID dedupu predbehne idempotentný marker, preto
  `skipped_already_applied` zostáva 0 a duplicity počíta
  `duplicate_fitid_skipped` (doktrína WI 346 rez 2).
- **QIF dedup bez FITID** — QIF nemá FITID; identita záznamu je kľúč
  `(dátum, suma, príjemca, poznámka, cieľ prevodu, rozdelenia)`. Re-import
  **tej istej** súboru preskočí idempotentný marker (`fin_applied_op`,
  fingerprint obsahu); rovnaký záznam z **iného** súboru padne hlasno na
  `UNIQUE` deriveovaného `tx_id` → `import_conflict_with_existing_data`
  (409) s rollbackom — zrkadlí to skutočnú existujúcu semantiku, nevymýšľa
  novú.