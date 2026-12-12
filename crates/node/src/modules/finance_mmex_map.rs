//! **WI 223 (F19):** mapovanie `.mmb` → model kníh — **NÁHĽAD BEZ ZÁPISU**
//! (dry-run), nad read-only čítačkou z WI 217 (`finance_mmex`). Doc 1019 §3–§4
//! (clean-room, D-104: kód MMEX som nečítal; názvy tabuliek/stĺpcov sú z
//! opisu formátu doc 1019).
//!
//! Čo tento modul **je**: mapovacia vrstva, ktorá vráti **náhľad** — počty
//! riadkov po tabuľkách, mapovacie záznamy (`fin_import_map`-tvar), report
//! zaokrúhlení a varovania — a **NIKAM nezapíše**. Žiadny `Store`, žiadny
//! `INSERT`, žiadny `fin.op`, žiadna projekcia, žiadna mutujúca ruta. Zdroj
//! je otvorený len na čítanie (WI 217) a toto sú jediné dotazy, ktoré idú
//! cezň: `SELECT`.
//!
//! # Rozhodnutia tohto rezu (doslovne zapísané na kartu WI 223)
//!
//! - **Peniaze:** zdroj je `REAL`/`NUMERIC` (float) → i64 **minor units**
//!   podľa `CURRENCYFORMATS_V1.SCALE`. `SCALE` je **násobok** (doc 1019 §3.7:
//!   „100 = 2 desatinné miesta“), teda `SCALE=1` → 0 miest (JPY),
//!   `SCALE=100` → 2 miesta (CZK/EUR). Mierka je **VŽDY zo zdroja**;
//!   chýbajúca/neznamá mena alebo neplatný `SCALE` je **menovitá chyba
//!   riadka**, nikdy tiché `2` (poučenie z blockeru karty WI 222).
//! - **Zaokrúhlenie:** jediné pravidlo `round_half_away_from_zero`; každé
//!   zaokrúhlenie so nenulovým rozdielom ide **doslovne** do reportu
//!   `roundings` (zdroj, riadok, stĺpec, surová hodnota, minor units,
//!   delta v 1e-6 minor units). Nulová suma je **platná nula** — nie chyba
//!   a nie zaokrúhlenie (WI 222 tu zlyhalo).
//! - **Do `fin_*` nikdy `f64` (D-35):** náhľad drží iba i64 minor units.
//! - **ID i64** (doc 1019 §2, SUID od 1.9.0); **`-1` = nevyplnené**
//!   (`TOACCOUNTID`/`PAYEEID` pri prevode, `CATEGID` pri splite, koreň
//!   stromu kategórií).
//! - **`DELETEDTIME` = kôš (D-09):** riadok sa mapuje so značkou koša
//!   a počítá samostatne; nikdy hard delete.
//! - **`STATUS` skratky** `""`/`R`/`V`/`F`/`D` (doc 1019 §3.2 ⚠); neznáma
//!   skratka je varovanie, nie tichý prepis.
//! - **Dátumy** `YYYY-MM-DD` aj `YYYY-MM-DDTHH:MM:SS` (doc 1019 §3).
//! - **`REPORT_V1`** (SQLCONTENT/LUACONTENT): „Nikdy nespúšťať“ → mapuje sa
//!   len ako **neaktívny archív** (názov/skupina/popis) a report obsahuje
//!   zoznam „treba prerobiť v Report builderi“; obsah sa nespúšťa.
//! - **`PAYEE_V1.PATTERN` a `CUSTOMFIELD_V1.PROPERTIES`** (regex/JSON z
//!   cudzieho súboru): **nespúšťať/nekompilovať** — hodnoty sa prenášajú
//!   ako text a náhľad nesie varovanie.
//! - **WI 239 (karta, doslovne):** prítomnosť `REPORT_V1` a `ATTACHMENT_V1`
//!   je hlásená **POČTOM** (`SELECT COUNT(*)`) a menovitými varovaniami
//!   `report_content_never_executed`, `attachment_zip_missing`,
//!   `attachment_reftype_unverified`; prítomnosť cudzieho regexu
//!   (`PAYEE_V1.PATTERN`, `CUSTOMFIELD_V1.PROPERTIES`) je hlásená menovito
//!   `foreign_regex_requires_decision` s **počtom výskytov**
//!   (`IS NOT NULL`). Regex sa **NIKDY nekompiluje ani nevyhodnocuje**
//!   (žiadny `Regex::new`/`RegexSet` nad cudzím obsahom — licencia-gate
//!   blokátor); do reportu nikdy nejde hodnota, ani jej dĺžka, hash či
//!   skrátený úryvok — iba počet.
//! - **`ACCESSINFO`** („často heslá“, doc 1019 §3.1): **neimportovať**;
//!   neprázdna hodnota = varovanie, hodnota sa nikam neprenáša.
//! - **`SETTING_V1` / `USAGE_V1`**: neimportovať (doc 1019 §3.8/§4) —
//!   náhľad ich hlási v `skipped_tables`.
//! - **`fin_import_map` tabuľka v našej DB zatiaľ NEEXISTUJE** — migráciu
//!   vyžaduje až zápisový rez (D-100: len s OK druhého manažéra). Náhľad
//!   preto vracia mapovacie záznamy **v pamäti** s `proposed_target_id`
//!   (provizorné per-cieľová sekvencia od 1); skutočné `target_id` priradí
//!   až zápis. Toto je doslovne na karte.
//! - **Ciele `target_table`** používajú **skutočné** názvy našej schémy,
//!   ktoré už existujú (`fin_account`, `fin_currency`, `fin_rate_history`,
//!   `fin_transaction`, `fin_tx_split`, `fin_payee`, `fin_category`,
//!   `fin_tag`, `fin_tx_tag`, `fin_field_def`, `fin_field_value`,
//!   `fin_attachment`); pre cieľové tabuľky, ktoré ešte nevznikli,
//!   náhľad uvádza plánovaný názov z karty/doc 1019 §4
//!   (`fin_schedule`, `fin_schedule_split`, `fin_budget_period`,
//!   `fin_budget_entry`, `fin_asset`, `fin_stock`, `fin_price`, `fin_trade`,
//!   `fin_txn_link`, `fin_payee_pattern`, `fin_report`, `fin_book_setting`).
//! - **Poradie mapovania** (karta): kniha → účty → meny/kurzy (CURRENCYID!)
//!   → transakcie → splity → príjemcovia → kategórie → tagy → plány →
//!   rozpočty → majetok → akcie → TRANSLINK → vlastné polia → prílohy →
//!   reporty → nastavenia.
//! - **Read-only zdroj:** žiadne `WITH RECURSIVE`, žiadne `OFFSET`,
//!   žiadne indexy (cudzia DB je cudzia). Stromy kategórií sa v náhľade
//!   nepretriedajú rekurzívne — stačia ploché počty; ak by zápisový rez
//!   potreboval rekurziu, je to **otázka na kartu**, nie obohatenie.
//! - **Fingerprint** (doc 1019 §4): hash identity zdrojovej DB — `UID`
//!   v `INFOTABLE_V1`, ak existuje (⚠ overiť; čítame schema-agnosticky
//!   ako WI 217), inak hash prvých záznamov (účty + transakcie) + názov.

//! **WI 232 (F19, doplnenie WI 223):** pridaná hĺbka entít
//! `STOCK_V1`/`STOCKHISTORY_V1`/`SHAREINFO_V1` → `fin_stock`/`fin_price`/
//! `fin_trade`, `ASSETS_V1` → `fin_asset`, `TRANSLINK_V1` → `fin_txn_link`,
//! `CUSTOMFIELD_V1`/`CUSTOMFIELDDATA_V1` → `fin_field_def`/`fin_field_value`
//! (doc 1019 §3.11–§3.15, §4). Náhľad stále **nezapisuje** — iba `SELECT`.
//! - **Prasknuté referencie** (cudzí `STOCKID`/`SYMBOL`, `CHECKINGACCOUNTID`
//!   bez transakcie, `LINKRECORDID=-1`, `FIELDID` bez pola, `HELDAT` bez
//!   účtu, `CATEGID` splitu bez kategórie) sú menovitá chyba
//!   `mmex_dangling_ref` (D-64), nikdy tichá filtrácia.
//! - **Miera cien akcie:** doc 1019 §3.12 NEUVÁDZA `CURRENCYID` v `STOCK_V1`
//!   — jediná mena, ktorú akcia podľa docu pozná, je mena účtu `HELDAT`.
//!   Mierka beriem z `HELDAT` a predpoklad hlásim menovitým varovaním
//!   `stock_scale_from_heldat` (⚠ overiť na MMEX fixtures, WI 216);
//!   tichá `2` je zakázaná aj tu (WI 222).
//! - **`ASSETS_V1.ASSETSTATUS`:** doc 1019 §3.11 = `Open`/`Closed`. Karta
//!   WI 232 spomína skratky `""`/`R`/`V`/`F`/`D` — tie patria transakcii
//!   (§3.2), nie majetku; neznáma hodnota je menovité varovanie
//!   `asset_unknown_status`, nikdy tiché preskočenie. Z majetku
//!   **nevzniká transakcia** — transakcie majetku sú bežné transakcie
//!   prepojené cez `TRANSLINK_V1` (doc 1019 §3.11/§3.14).
//! - **`TRANSLINK_V1`:** doc 1019 §3.14 viaže transakciu na záznam
//!   `Asset`/`Stock` (nie je to prevod medzi účtami — ten je
//!   `TRANSCODE=Transfer` v §3.2). `LINKTYPE` mimo `Asset`/`Stock` je
//!   menovité varovanie; `-1` v `LINKRECORDID` = nevyplnené (§3) →
//!   `mmex_dangling_ref`.
//! - **`STOCKHISTORY_V1`:** karta WI 232 hovorí `STOCKID`, doc 1019 §3.12
//!   menuje `SYMBOL`. Čítame oboje tolerantne a cudziu referenciu hlásime
//!   menovito podľa toho, čo stĺpec v zdroji skutočne je.

//! **WI 233 (F19, doplnenie WI 223/232):** pridaná hĺbka
//! `TAG_V1`/`TAGLINK_V1` → `fin_tag`/`fin_tx_tag` a
//! `BUDGETYEAR_V1`/`BUDGETTABLE_V1`/`BUDGETSPLITTRANSACTIONS_V1` →
//! `fin_budget_period`/`fin_budget_entry`/`fin_schedule_split`
//! (doc 1019 §3.6, §3.9, §3.10, §4). Náhľad stále **nezapisuje** — iba
//! `SELECT`.
//! - **`TAGLINK_V1`** viaže tag cez `REFTYPE`+`REFID` (doc 1019 §3.6).
//!   Presné reťazce `REFTYPE` sú v docu „⚠ overiť“ a bez MMEX fixtúry
//!   (WI 216 — 8 slotov manifestu prázdnych) **overené nie sú**. Preto:
//!   kandidátska množina reťazcov je odvodená od tabuliek, na ktoré väzba
//!   ukazuje, a jej nepotvrdenosť hlásim menovitým varovaním
//!   `taglink_reftype_unverified`. **Neznámy `REFTYPE` je menovité
//!   varovanie `taglink_unknown_reftype`, NIE tichá filtrácia** — riadok sa
//!   naďalej mapuje, len `REFID` nedá overiť (karta WI 233).
//! - **Prasknutý `REFID`/`TAGID`** (neexistujúci cieľ, `-1` = nevyplnené)
//!   je menovitá chyba `mmex_dangling_ref` (D-64), nikdy ticho.
//! - **Rozpočty:** `BUDGETTABLE_V1` má v starších verziách model
//!   `CATEGID`+`SUBCATEGID` (doc 1019 §2/§3.10 ⚠ vs. nové `PARENTID`).
//!   Tvar zisťujem podľa prítomnosti stĺpca `SUBCATEGID` v zdroji;
//!   neznáma kombinácia (stĺpec je, `SUBCATEGORY_V1` nie) je varovanie
//!   `budget_category_model_ambiguous`, **nie tichá domnienka**.
//! - **Mierka rozpočtov** je VŽDY zo zdroja: základná mena knihy
//!   (`INFOTABLE_V1` kľúč `BASECURRENCYID`, doc 1019 §3.7/§3.8 ⚠) →
//!   `CURRENCYFORMATS_V1.SCALE`. Neexistujúca základná mena je menovité
//!   **varovanie** `budget_scale_missing` — **tichá `2` je zakázaná** (WI 222
//!   dostal za to blocker dvakrát). Je to varovanie, NIE chyba: riadky
//!   rozpočtu aj splitov sa mapujú ďalej, len sa NEKONÁ prevod sumy na minor
//!   units — chýbajúca mierka vypovedá o prevode, nie o platnosti riadku, a
//!   preto nesmie riadok zamietnuť (WI 242 N1: doc sedí na kód, správanie
//!   sa nemení). Jediné zaokrúhlenie `round_half_away_from_zero`, každá
//!   nenulová strata ide do reportu.
//! - **Súčty splitov rozpočtu** (`BUDGETSPLITTRANSACTIONS_V1`) idú cez
//!   i64 `checked_add`, nikdy `f64` (D-35); pretečenie sčítania je
//!   menovitá chyba `budget_split_sum_overflow`.
//! - **Znamienko `AMOUNT`** (príjem kladný / výdavok záporný) je
//!   doc 1019 §3.10 „⚠ overiť“ → náhľad ho nepretavuje a hlási
//!   `budget_sign_unverified`.
//! - **`BUDGETYEAR_V1.BUDGETYEARNAME`:** tvar `"2026"` (ročný) /
//!   `"2026-03"` (mesačný) je ⚠; iný tvar je varovanie
//!   `budgetyear_name_unknown`, riadok sa mapuje ďalej.

//! **WI 235 (F19, doplnenie WI 223/232/233):** bezpečnostný rez náhľadu —
//! neimportované veci sa HLÁSIA menovito a s POČTOM riadkov, nikdy s
//! hodnotou (doc 1019 §3):
//! - **`ACCESSINFO`** (doc 1019 §3.1, doslovne: „prístupové údaje (často
//!   heslá!) → **neimportovať predvolene**“): náhľad spočíta riadky
//!   `ACCOUNTLIST_V1` s neprázdnu hodnotou, zapíše ich do
//!   `skipped_row_counts` a varuje menovito `accessinfo_not_imported`.
//!   Hodnota sa NEDOSTANE do reportu — ani skrátená, ani hash. Dôkaz je
//!   test, ktorý do `ACCESSINFO` vloží marker a assertne
//!   `!report.contains(MARKER)` (presný zápor, nie „nevyzerá, že tam je“).
//! - **`SETTING_V1` / `USAGE_V1`** (doc 1019 §3.8, doslovne: „`SETTING_V1`
//!   (nastavenia vzhľadu) a `USAGE_V1` (štatistika používania)
//!   **neimportujeme**“; §4: „neimportuje sa“): prítomnosť sa hlási
//!   počtom riadkov (`skipped_row_counts`) a menovitými varovaniami
//!   `setting_v1_not_imported` / `usage_v1_not_imported`. Ich hodnoty sa
//!   **nikdy nečítajú** — počet beriem iba z `SELECT COUNT(*)`, nikdy
//!   `SELECT *`. Prítomnosť tabuľky teda NIE JE ticho preskočená.
//! - **`ACCESSINFO_V1` ako tabuľka:** doc 1019 menuje `ACCESSINFO` ako
//!   stĺpec `ACCOUNTLIST_V1` (§3.1); ak zdroj obsahuje aj tabuľku
//!   rovnakého mena (schema-agnostická obrana, WI 217), počítam ju tým
//!   istým menovitým kódom `accessinfo_not_imported` a opäť iba
//!   `COUNT(*)` — hodnoty sa nikdy nečítajú.
//! - **`INFOTABLE_V1` → `fin_book_setting` „len vybrané kľúče“**
//!   (doc 1019 §4, doslovne): náhľad varuje menovito
//!   `infotable_selected_keys_only` a uvádza zoznam vybraných kľúčov
//!   (sekcia 16) plus počet kľúčov, ktoré sa neimportujú. Ani tu sa
//!   hodnoty neimportovaných kľúčov do reportu nedostávajú.
//! - Náhľad stále **nezapisuje** — iba `SELECT` a `SELECT COUNT(*)`.

//! **WI 237 (F19, doplnenie WI 223/232/233/235):** hĺbka plány —
//! `BILLSDEPOSITS_V1` → `fin_schedule` s REPEATS kódmi **menovito**
//! (doc 1019 §3.9/§4). Náhľad stále **nezapisuje** — iba `SELECT`.
//! - **REPEATS 0–16 mapujem menovito** (`schedule_repeat_name`):
//!   0 `none`, 1 `weekly`, 2 `bi_weekly`, 3 `monthly`, 4 `every_2_months`,
//!   5 `quarterly`, 6 `half_yearly`, 7 `yearly`, 8 `every_4_months`,
//!   9 `every_4_weeks`, 10 `daily`, 11 `in_n_days`, 12 `in_n_months`,
//!   13 `every_n_days`, 14 `every_n_months`, 15 `monthly_last_day`,
//!   16 `monthly_last_workday`. Každý kód je v doc 1019 §3.9 „⚠ overiť“
//!   a bez MMEX fixtúry (WI 216: 8 slotov manifestu prázdnych) overený
//!   **nie je** → náhľad hlási raz za tabuľku `schedule_repeats_unverified`.
//! - **Neznámy/nezmapovaný `REPEATS`** (kód mimo 0–16, NULL, nečitateľné,
//!   chýbajúci stĺpec) = menovité varovanie `schedule_repeats_unknown`
//!   per riadok, NIE tichá domnienka a NIE tichá filtrácia — riadok sa
//!   naďalej mapuje, len opakovanie nedokážem pomenovať.
//! - **`+100` / `+200` = režim automatického vykonania** (s potvrdením /
//!   potichu), doc §3.9 „⚠ overiť“ a bez fixtúry → samostatné menovité
//!   varovanie `schedule_exec_mode_unverified`; **nikdy „predvolene
//!   manual“** a nikdy tiché ignorovanie režimu.
//! - **Prasknuté `ACCOUNTID`/`TOACCOUNTID`/`PAYEEID`/`CATEGID`** =
//!   menovitá chyba `mmex_dangling_ref` (D-64), nikdy tichá filtrácia;
//!   **`-1` = nevyplnené** (doc 1019 §3) ošetrované sentinelne, NIE ako
//!   id — `ACCOUNTID=-1` je plán bez účtu = menovitá chyba,
//!   `TOACCOUNTID`/`PAYEEID`/`CATEGID` `-1` = nevyplnené, nie väzba.
//! - **Neznáme `STATUS` skratky** (rovnaké pole ako §3.2: `""`/R/V/F/D ⚠)
//!   = menovité varovanie `schedule_status_unknown`, nie tichý prepis.
//! - **Kôš (D-09):** `DELETEDTIME` neprázdny → riadok sa mapuje so
//!   značkou koša a počíta samostatne, **nikdy hard delete**. Doc §3.9
//!   stĺpec neuvádza → čítam schema-tolerantne, len ak v zdroji je.
//! - **Peniaze (D-35/D-74/D-75):** `TRANSAMOUNT` v mene zdrojového účtu,
//!   `TOTRANSAMOUNT` v mene cieľového (doc §3.2/§3.9); mierka VŽDY zo
//!   zdroja (`CURRENCYFORMATS_V1.SCALE`), nikdy tiché `2` (WI 222);
//!   jediné zaokrúhlenie `round_half_away_from_zero`, každá nenulová
//!   strata do reportu; i64 minor units, nikdy `f64`.

//! **WI 241 (F19, doplnenie WI 223/232/233/235/237/239):** legacy model
//! kategórií — `CATEGORY_V1` + `SUBCATEGORY_V1` s `SUBCATEGID` (staré MMEX
//! 1.4–1.7, doc 1019 §2/§3.5; ⚠ „od ktorej verzie“ je NEoverená otázka,
//! WI 216: 8 slotov MMEX fixtúr prázdnych) → JEDEN strom kategórií
//! **menovito**. Náhľad stále **nezapisuje** — iba `SELECT`.
//! - **Prítomnosť `SUBCATEGORY_V1` je HLÁSENÁ** menovitým varovaním
//!   `category_model_legacy_subcategory_v1` s **počtom riadkov** — nikdy
//!   ticho preskočená.
//! - **Zlúčenie do jedného stromu:** `SUBCATEGORY_V1.CATEGID` ukazuje na
//!   rodiča v `CATEGORY_V1`; koreň stromu má `parent_id = -1` (doc 1019
//!   §3). Strom sa počíta **PLOCHO** — mapovanie `id → parent_id` v Ruste
//!   (iteratívne, memoizované), **bez rekurzívneho CTE a bez `OFFSET`**
//!   (blokátor karty; platí aj pre tento rez).
//! - **Prasknutý rodič** (`CATEGID`/`PARENTID` mimo `CATEGORY_V1`, `-1`
//!   v `SUBCATEGORY_V1.CATEGID` = podkategória bez rodiča) je menovitá
//!   chyba `mmex_dangling_ref` (D-64), **NIE tichá filtrácia** — uzol
//!   zostáva v strome s `depth = None`.
//! - **Cyklus v `PARENTID` reťazci** je menovitá chyba `mmex_category_cycle`
//!   **PRÁVE PRE KAŽDÝ UZOL, KTORÝ NA CYKLE LEŽÍ** (cudzí súbor môže
//!   obsahovať 1→2→1; karta WI 245, review #2956 N2) — nie len pre uzol,
//!   kde prechádzka cyklus odhalila. Uzol, ktorý do cyklu LEN vedie, zostáva
//!   s `depth = None` a bez cyklovej chyby. Uzol zostáva v strome,
//!   `depth = None`, nikdy tichá filtrácia.
//! - **Konflikt modelov:** zdroj obsahuje OBOJE (`SUBCATEGORY_V1` aj
//!   `CATEGORY_V1.PARENTID`) → menovité varovanie `category_model_ambiguous`
//!   (rozpoznávanie tvaru je JEDEN kód zdieľaný s rozpočtovou vetvou
//!   WI 233 — `category_model_shape`, nekopírovať). Model sa **NIKDY
//!   nevyberá ticho**; mapujú sa obe tabuľky a strom je ich zjednotenie
//!   s týmto menovitým varovaním.
//! - **Kôš (D-09):** `DELETEDTIME` (doc §3.5 ho neuvádza → čítam
//!   schema-tolerantne, len ak v zdroji je) → uzol sa mapuje so značkou
//!   koša a počíta sa v `TableCount.trash`, **nikdy hard delete**.

//! **WI 243 (F19, doplnenie WI 223/232/241):** strom príjemcov —
//! `PAYEE_V1.PARENTID` (MMEX 1.9.0+ má príjemca strom, koreň `-1`;
//! karta WI 243, doc 1019 §3.4/§4 `PAYEE_V1 → fin_payee`) **menovito**.
//! Náhľad stále **nezapisuje** — iba `SELECT`.
//! - **Prítomnosť stĺpca `PARENTID` je HLÁSENÁ** (`payee_hierarchy =
//!   "parentid"`); CHÝBA (staršie MMEX) → menovité varovanie
//!   `payee_hierarchy_absent` — **NIE tichá domnienka**, že plochá
//!   zbierka z WI 223 je v poriadku. Zisťujem zo schémy zdroja
//!   (`table_columns`), nie z verzie.
//! - **Strom sa počíta PLOCHO** — mapovanie `id → parent_id` v Ruste
//!   (iteratívny walk s memoizáciou, zdieľaný kód `flat_tree_depths`
//!   s WI 241), **bez `WITH RECURSIVE` a bez `OFFSET`** (blokátor
//!   karty). Koreň má `parent_id = -1` (karta, doslovne).
//! - **Prasknutý rodič** (`PARENTID` mimo `PAYEE_V1`) je menovitá chyba
//!   `mmex_dangling_ref` **s ID** (D-64), **NIE tichá filtrácia** — uzol
//!   zostáva v strome s `depth = None`.
//! - **Cyklus v `PARENTID` reťazci** (cudzí súbor môže obsahovať
//!   1→2→1) je menovitá chyba `payee_parent_cycle`; náhľad **nesmie
//!   spadnúť ani bežať donekonečna** — memoizovaný iteratívny walk
//!   končí, uzly ostávajú s `depth = None`.
//! - **`HISTORYNUM`/`HISTORYDATE` a online-banking polia**
//!   (`CUSTONLINECATID`/`CUSTONLINENAME`; karta: online-banking polia
//!   sa NEimportujú, `HISTORYNUM`/`HISTORYDATE` ⚠ nie v každej verzii)
//!   sú hlásené menovito `payee_online_fields_not_imported` — zisťujem
//!   **iba prítomnosť stĺpcov** (hlavička výsledku, `LIMIT 0`), hodnoty
//!   sa nikdy nečítajú a **NIKDY sa neimportujú**.

//! **WI 244 (F19, doplnenie WI 223/232):** `SPLITTRANSACTIONS_V1` (doc
//! 1019 §3.3, §4 → `fin_txn_split`) — súčet splitov **i64** a nesúčet
//! **hlásený menovito**. Náhľad stále **nezapisuje** — iba `SELECT`.
//! - **Prítomnosť `SPLITTRANSACTIONS_V1` je HLÁSENÁ** menovitým varovaním
//!   `split_rows_present` s **počtom riadkov** — nikdy ticho preskočená
//!   (anti-fikcia karty; počet je aj v `TableCount`).
//! - **Prasknutý `TRANSID`** (ukazuje na neexistujúci riadok
//!   `CHECKINGACCOUNT_V1`) = menovitá chyba `mmex_dangling_ref` **s ID**
//!   (WI 232, D-64), NIE tichá filtrácia.
//! - **Súčet splitov per `TRANSID`** ide cez i64 `checked_add` v minor
//!   units, **nikdy `f64`** (D-35; starý `split_sum_unverified` s f64
//!   súčtom tým zaniká). Mierka **VŽDY zo zdroja** — mena zdrojového účtu
//!   transakcie (`CURRENCYFORMATS_V1.SCALE`); nezistená mierka = menovité
//!   varovanie `split_scale_unknown`, **nikdy tiché `2`** (WI 222).
//! - **Nesúčet so sumou hlavičky** je hlásený menovito
//!   `split_sum_mismatch` s **OBOJMI sumami v minor units** (súčet
//!   riadkov vs. `TRANSAMOUNT` hlavičky; doc 1019 §3.3 „Súčet riadkov =
//!   TRANSAMOUNT transakcie ⚠ overiť (inak varovanie)“ → varovanie, nie
//!   tiché zakrytie — práve to D-35 zakazuje). Nečitateľná/nezmapovateľná
//!   suma hlavičky = menovité `split_sum_header_unreadable`, NIE ticho.
//! - **Pretečenie súčtu** = menovitá chyba `split_sum_overflow` (vzory
//!   `budget_split_sum_overflow` WI 233, `mmex_amount_overflow` WI 223);
//!   sčítavam sa hlási, `f64` záchrana neexistuje.
//! - **`-1` v `CATEGID`/`SUBCATEGID` = nenastavené** (doc 1019 §3), NIE
//!   dangling; prasknutý `SUBCATEGID` (starý model, nie je v
//!   `SUBCATEGORY_V1`) = menovitý `mmex_dangling_ref`; stĺpec
//!   `SUBCATEGID` bez `SUBCATEGORY_V1` = menovité varovanie
//!   `split_category_model_ambiguous` (vzor `budget_category_model_ambiguous`
//!   WI 233, rozpoznávanie zdieľaným kódom `category_model_shape` WI 241).
//! - **Kôš (D-09):** `DELETEDTIME` (doc §3.3 ho neuvádza → čítam
//!   schema-tolerantne, len ak v zdroji je) → riadok sa mapuje so
//!   značkou koša a počíta v `TableCount.trash`, **nikdy hard delete**.

//! **WI 246 (F19, doplnenie WI 223/232):** `TRANSLINK_V1` (doc 1019
//! §3.14, §4 → `fin_txn_link`) — **párové prenosy** MMEX: jeden riadok
//! viaže dva konce toho istého pohybu, `TransID` ↔ `ToTransID`. Náhľad
//! stále **nezapisuje** — iba `SELECT`.
//! - **Prítomnosť `TRANSLINK_V1` je HLÁSENÁ** menovitým varovaním
//!   `translink_rows_present` s **počtom riadkov** (vzor
//!   `split_rows_present` WI 244) — nikdy ticho preskočená; počet je aj
//!   v `TableCount`, ktoré má naplnený `trash`.
//! - **Tvar riadku zisťujem zo zdroja, NIE domnienkou:** MMEX píše
//!   `TransID`/`ToTransID` s veľkým T → čítam `col_idx`-om, ktorý
//!   matchuje názvy bez ohľadu na veľkosť písmen. Riadok, ktorý nesie
//!   pár, **nedostáva menovitú chybu na `CHECKINGACCOUNTID`**, ktorý
//!   v tomto tvare nemá zmysel (WI 232 kontrola beží len pre viazací
//!   riadok — fikcia by bola hlásiť prasknuté viazanie tam, kde nie je
//!   čo viazať).
//! - **Prasknutý koniec páru** (`TransID` alebo `ToTransID` mimo
//!   `CHECKINGACCOUNT_V1`) = menovitá chyba `mmex_dangling_ref` **s ID**
//!   (WI 232/244, D-64), NIE tichá filtrácia. Jeden TRANSLINK riadok
//!   definuje pár **naraz** → per-riadok kontrola stačí, chyby sa
//!   **neduplikujú pre oba smery** (karta: ak existuje A→B, B→A je
//!   ten istý link).
//! - **Osirotený pár** (`TransID == ToTransID`, link na seba) je
//!   menovité varovanie `translink_self_pair`; sumy strán sa pri ňom
//!   neporovnávajú, lebo pár nemá dva konce.
//! - **Sumy oboch strán:** oba konce sú riadky `CHECKINGACCOUNT_V1` s
//!   vlastnou `TRANSAMOUNT` a menou. Porovnávame `|minor(A)|` vs.
//!   `|minor(B)|` v **i64** (abs hodnota — transfer má jednu stranu
//!   zápornú, doc §3.2), **nikdy `f64`** (D-35). Nesúhlas = menovité
//!   varovanie `translink_amount_mismatch` s **OBOJMI sumami v minor
//!   units** (vzor `split_sum_mismatch` WI 244). Koniec bez zmapovanej
//!   sumy (jeho riadok hlásí vlastnú chybu) = menovité
//!   `translink_amount_unreadable`, NIE ticho.
//! - **Mierka každého konca z `account_decimals` jeho účtu**
//!   (`CURRENCYFORMATS_V1.SCALE`); nezistená = menovité
//!   `translink_scale_unknown` **raz za link**, **nikdy tiché `2`**
//!   (WI 222). Bez mierky sa neporovnáva — žiadne `f64` obalenie.
//! - **Kôš (D-09):** `DELETEDTIME` (doc §3.14 ho neuvádza → čítam
//!   schema-tolerantne, len ak v zdroji je) → riadok sa mapuje so
//!   značkou koša a počíta v `TableCount.trash`, **nikdy hard delete**.
//! **WI 247 (F19, doplnenie WI 223/232/244):** `ACCOUNTLIST_V1` je
//! **účtovná hlavička** (účet) — `INITIALBAL` v i64 minor units a
//! `STATUS`/`ACCOUNTTYPE` hlásené **menovito**. Náhľad stále
//! **nezapisuje** — iba `SELECT`.
//! - **Peniaze (D-35):** `INITIALBAL` = POČIATOČNÝ ZUSTATOK = peniaze →
//!   i64 minor units cez mierku zo zdroja (`CURRENCYFORMATS_V1.SCALE`,
//!   doc 1019 §3.1/§3.7; helpery `decimals_from_scale`/`to_minor_units`
//!   z WI 223). Nikdy `f64`/`double`/`toStringAsFixed`; mierka VŽDY zo
//!   zdroja — účet bez čitateľnej mierky je menovitá chyba
//!   `account_initialbal_scale_missing` (vzor `mmex_currency_missing`),
//!   **NIE tiché `2`** (WI 222); neplatná hodnota je menovitá chyba
//!   `mmex_amount_overflow` / `mmex_amount_unreadable` (D-64).
//! - **`ACCOUNTTYPE`/`STATUS` menovito:** známy kód → menovitý názov
//!   (`account_type_name`: slovník doc 1019 §3.1 `Cash, Checking, Term,
//!   Investment, Credit Card, Loan, Asset, Shares`; `account_status_name`:
//!   `Open`/`Closed, §3.1). Neznámy kód = menovité
//!   `account_type_unknown` / `account_status_unknown` **s hodnotou**,
//!   nikdy tichý predvolený typ. Karta WI 247 spomína pre `STATUS`
//!   skratky `""`/R/V/F/D — tie patria STATUS transakcie (doc §3.2 ⚠),
//!   nie účtu (§3.1 = `Open`/`Closed`); dokument je zdroj pravdy, preto
//!   neznáme hodnoty vrátane skratiek hlásim menovito s hodnotou a
//!   označujem ⚠ pre MMEX fixtúru (WI 216: 8 slotov manifestu prázdnych).
//! - **`INFOTABLE_V1` defaults (doc §3.8):** kľúče `DEFAULTACCOUNTID`/
//!   `DEFAULTCURRENCYID` sa hlásia menovito `infotable_default_account` /
//!   `infotable_default_currency` (presné názvy kľúčov sú v docu „⚠
//!   overiť na fixtures“); ak ukazujú na neexistujúci účet/menu, je to
//!   menovitá chyba `mmex_dangling_ref` **s ID** (D-64); `-1` =
//!   nevyplnené (doc §3), NIE dangling.
//! - **Online banking (karta, doslovne „NEimportovať“):** stĺpce
//!   `CUSTONLINEID`/`CUSTONLINENAME`/`CUSTONLINECATID` sú hlásené
//!   menovito `account_online_fields_not_imported` — zisťujem **iba
//!   prítomnosť stĺpcov** (`LIMIT 0` hlavička), hodnoty sa nikdy
//!   nečítajú a NIKDY neimportujú (vzor
//!   `payee_online_fields_not_imported` WI 243; doc §3.1 ich neuvádza →
//!   schema-tolerantné zistenie).
//! - **Kôš (D-09):** `DELETEDTIME` neprázdny → účet sa mapuje a počíta
//!   v `TableCount.trash`, **nikdy hard delete** (doc §3.1 stĺpec
//!   neuvádza → čítam schema-tolerantne, len ak v zdroji je; vzory
//!   WI 237/241/244).
//!
//! **WI 249 (F19, doplnenie WI 223 — `CURRENCYFORMATS_V1` je tabuľka
//! mien):** kolízie mien/scale a oddelovače sa hlásia **menovito**;
//! náhľad stále **nezapisuje** — iba `SELECT` — a **nikdy neprepisuje
//! čísla**.
//! - **Kolízia mien (karta a):** rovnaké `CURRENCYNAME` pri **rôznych**
//!   `CURRENCYID` = menovité `currency_name_ambiguous` s menom a zoznamom
//!   ID + ich `SCALE`. Náhľad **NIKDY nevyberá menu podľa mena** — import
//!   riešiaci menu podľa mena by ticho zvolil spätnú mierku (JPY 0 miest
//!   vs EUR 2), čo je priama D-35 zona. Každé ID si necháva svoju mierku.
//! - **Kolízia mierky (karta b):** ten istý `CURRENCYID` s **rôznym**
//!   `SCALE` = menovité `currency_scale_conflict` **s oboma hodnotami**;
//!   mierka pre ID sa **neurčí** — ani prvý, ani posledný riadok sa
//!   netichý; downstream to zlyhá menovito (`*_scale_missing`).
//! - **Oddelovače (karta c):** `DECIMAL_POINT`/`GROUP_SEPARATOR`
//!   (doc 1019 §3.7) resp. `DECIMALPOINT`/`DECIMALSEPARATOR`/
//!   `GROUPSEPARATOR` (mená z karty WI 249, ⚠) sa čítajú a pre menu,
//!   kde desatinný oddelovač nie je `.`, hlásia menovito
//!   `currency_separators_nonstandard`. Ich hodnota sa **NIKDY nepoužije**
//!   na prepis/preparsovanie čiastok — čiastky idú z numerickej hodnoty
//!   cez mierku (`decimals_from_scale`/`to_minor_units`, WI 223);
//!   v produkte neexistuje žiadne prepínanie desatinnej čiarky.
//! - **`SCALE` mimo rozsahu (karta d):** záporný alebo > 18 desatinných
//!   miest = `mmex_bad_scale`, **nikdy tiché `2`** (WI 222).
//! - **`PATTERN` (karta e):** v `CURRENCYFORMATS_V1` je cudzí regex
//!   (§3.13 „nikdy nespúšťať“, WI 239) — prítomnosť sa hlási **počtom**
//!   `IS NOT NULL` pod kódom `foreign_regex_requires_decision`;
//!   kompiláciu/vyhodnotenie cudzieho regexu tu nič nespúšťa, hodnoty sa
//!   nevypisujú ani nehášujú.
//! - **Chýbajúci stĺpec `SCALE` (karta f):** `mmex_currency_missing`
//!   (vzor WI 222) — chýba stĺpec, nie hodnota; nie `mmex_bad_scale`.

//! **WI 248 (F19, doplnenie WI 223/237/247):** prevod medzi účtami je
//! riadok s `TOACCOUNTID` a cieľovou sumou — v MMEX schéme (doc 1019
//! §3.2/§3.9) sa táto suma menuje `TOTRANSAMOUNT`; karta WI 248 hovorí
//! `TOAMOUNT`, preto defenzívne čítam aj stĺpec `TOAMOUNT`, ak ho zdroj
//! má. Účty majú RÔZNE meny (`ACCOUNTLIST_V1.CURRENCYID`), teda
//! `TRANSAMOUNT` je v mene ZDROJOVÉHO účta a cieľová suma v mene CIEĽOVÉHO
//! účta. Náhľad stále **nezapisuje** — iba `SELECT`; žiadny `Store`,
//! `INSERT`, `fin.op`, projekcia ani mutujúca ruta.
//! - **Obe nohy do minor units svojej meny (D-35):** zdrojová noha =
//!   mena zdrojového účta (`CURRENCYID` riadka → `CURRENCYFORMATS_V1.SCALE`),
//!   cieľová noha = `TOCURRENCYID` ak existuje, inak mena cieľového účta.
//!   Helpery `decimals_from_scale`/`to_minor_units` z WI 223; nikdy
//!   `f64`/`double`/`toStringAsFixed`, mierka VŽDY zo zdroja.
//! - **Prítomnosť menovito (karta a):** `transfer_legs_present` s POČTOM
//!   riadkov (vzor `split_rows_present` WI 244), nikdy ticho preskočená.
//! - **Prasknutý `TOACCOUNTID` (karta c):** menovitý `mmex_dangling_ref`
//!   **s ID** (D-64), NIE tichá filtrácia; `-1` = nevyplnené (doc §3),
//!   NIE dangling (karta g).
//! - **Neúplná noha (karta d):** `TOAMOUNT` bez `TOACCOUNTID` (alebo
//!   naopak) = menovitý `transfer_leg_incomplete`, NIE ticho preskočené.
//! - **Cieľová noha bez čitateľnej mierky (karta e):** menovitý
//!   `transfer_toamount_scale_missing` (vzor `account_initialbal_scale_missing`
//!   WI 247), NIE tiché `2` (WI 222).
//! - **Rozsah (karta f):** cieľová suma mimo i64 minor units = menovitý
//!   `mmex_amount_overflow` (vzor WI 223/247).
//! - **Kôš (D-09):** `DELETEDTIME` neprázdny → riadok sa mapuje a počíta
//!   v `TableCount.trash`, **nikdy hard delete**.
//!
//! **WI 256 (F19e-preview, doplnenie WI 223/244/246/248):** náhľad dostáva
//! **štruktúrovaný obsah** (report-only), nie len počty a sum-guardy:
//! - **`splits_preview`** — jedna položka za každý riadok
//!   `SPLITTRANSACTIONS_V1` s **platným `TRANSID`** (riadok s prasknutým
//!   `TRANSID` zostáva menovitý `mmex_dangling_ref`, do obsahu nepatrí —
//!   D-135); riadky koša sú v obsahu **s `in_trash = true`** (D-09) a
//!   existujúce počty/guardy (`split_sum_*`) sa **nemenia**. Suma je
//!   i64 **minor units** presne ako WI 244 (mierka meny zdrojového účta,
//!   nikdy `f64`, nikdy tiché `2`); `None` = mierka nezistená / suma
//!   neprevedená — nikdy tichá domnienka. Kategória sa reportuje **tak,
//!   ako ju reportuje zdrojový model** (rozpoznávanie `category_model_shape`
//!   WI 241): surové `CATEGORYID` (nový model) alebo `CATEGID`+`SUBCATEGID`
//!   (starý), plus vyriešený názov ak je resolvoiteľný, inak `None` s ID
//!   stále prítomným. `NOTES` schema-tolerantne (stĺpec, ktorý zdroj nemá,
//!   je `None`).
//! - **`transfers_preview`** — jedna položka za každý pár prepojený
//!   `TRANSLINK_V1` (`TransID`/`ToTransID`, WI 246), ktorého oba konce
//!   existujú v `CHECKINGACCOUNT_V1` (self-pair menovito zostáva varovaním,
//!   nie párom v obsahu). Údaje nohy **znovupoužívam z already-read máp**
//!   (`txn_account`, `txn_transamount_minor`, `account_decimals`) — žiadne
//!   druhé čítanie tabuliek. Sumy oboch nôh v i64 minor units (Option,
//!   lebo mierka môže byť nezistená — `translink_scale_unknown`),
//!   `from_currency_id`/`to_currency_id` = surové `CURRENCYID` účta nohy
//!   (`-1` = nevyplnené, doc §3), `scale_source_named` hovorí, odkiaľ
//!   mierka prišla (`account_currency` = CURRENCYFORMATS_V1.SCALE účta
//!   nohy; `unknown` = aspoň jedna noha bez čitateľnej mierky — nikdy
//!   tiché `2`).
//! - **Report-only (doslovne):** nové polia sú aditívne; žiadny zápis,
//!   žiadny `fin.op`, žiadna projekcia, žiadna migrácia
//!   (`FIN_SCHEMA_VERSION`/`FIN_PROJECTION_VERSION` nemenene), existujúce
//!   polia náhľadu (počty, guardy, varovania) nemenené.

use crate::modules::finance_mmex::MmbFile;
use rusqlite::types::Value as SqlValue;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{hash_map::Entry, BTreeMap, HashMap, HashSet};

// ---------------------------------------------------------------------------
// Peniaze: float zdroja → i64 minor units, jediné zaokrúhlenie
// ---------------------------------------------------------------------------

/// Jediné zaokrúhľovacie pravidlo importu (doc 1019 §3): half away from zero.
/// `None` mimo rozsah i64.
pub fn round_half_away_from_zero(x: f64) -> Option<i64> {
    if !x.is_finite() {
        return None;
    }
    let rounded = if x >= 0.0 {
        (x + 0.5).floor()
    } else {
        -((-x + 0.5).floor())
    };
    if rounded > i64::MAX as f64 || rounded < i64::MIN as f64 {
        return None;
    }
    Some(rounded as i64)
}

/// Počet desatinných miest z `CURRENCYFORMATS_V1.SCALE` (násobok, doc 1019
/// §3.7: `100` → 2 miesta, `1` → 0 miest). `None` = SCALE nie je nezáporná
/// mocnina desiatky → mierku **nepoužívame ticho**; volajúca strana musí
/// hlásiť menovitú chybu (WI 222 blocker: tiché `2` zakázané).
pub fn decimals_from_scale(scale: i64) -> Option<u32> {
    if scale < 1 {
        return None;
    }
    let mut rest = scale;
    let mut dec = 0u32;
    while rest % 10 == 0 {
        rest /= 10;
        dec += 1;
    }
    if rest == 1 {
        Some(dec)
    } else {
        None
    }
}

/// Prevod surovej hodnoty zdroja na i64 minor units. Vracia
/// `(minor_units, delta_e6)` kde `delta_e6` je rozdiel
/// `zaokrúhlená_hodnota − presná_hodnota` škálovaný 1e6 (integer, pre
/// report zaokrúhlení; nula = presné). Nulová suma je platná nula.
pub fn to_minor_units(raw: f64, decimals: u32) -> Option<(i64, i64)> {
    if !raw.is_finite() {
        return None;
    }
    let factor = 10f64.powi(decimals as i32);
    let exact = raw * factor;
    let minor = round_half_away_from_zero(exact)?;
    let delta = minor as f64 - exact;
    let delta_e6 = round_half_away_from_zero(delta * 1_000_000.0)?;
    Some((minor, delta_e6))
}

// ---------------------------------------------------------------------------
// Výstupné štruktúry náhľadu
// ---------------------------------------------------------------------------

/// Mapovací záznam — tvar budúcej `fin_import_map`
/// (batch, source_fingerprint, source_table, source_id, target_id).
/// `proposed_target_id` je **provizorný** (per-cieľová sekvencia od 1);
/// skutočné ID priradí až zápisový rez.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct MapRecord {
    pub source_table: &'static str,
    pub source_id: i64,
    pub target_table: &'static str,
    pub proposed_target_id: i64,
}

/// Položka reportu zaokrúhlení: každé zaokrúhlenie > 0 ide doslovne sem.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RoundingNote {
    pub source_table: &'static str,
    pub source_id: i64,
    pub column: &'static str,
    /// Surová hodnota zdroja (text, aby sa report dal čítať bez floatu).
    pub raw: String,
    pub minor_units: i64,
    /// `rounded − exact` v 1e-6 minor units (nenulové práve tu, kde sa
    /// zaokrúhľovalo).
    pub delta_e6: i64,
}

/// Menovitá chyba riadka zdroja (D-64: kódy sú mená, nie číselné fallbacky).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct MapRowError {
    pub source_table: &'static str,
    pub source_id: i64,
    pub code: &'static str,
    pub detail: String,
}

/// WI 241: uzol JEDNOTNÉHO stromu kategórií (legacy `SUBCATEGORY_V1` aj
/// nový `PARENTID` model zjednotený v jednej štruktúre). Hrany sú **ploché**
/// `id → parent_id` — žiadne `WITH RECURSIVE`, žiadne `OFFSET` (blokátor
/// karty); hĺbka sa počíta iteratívne v Ruste.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct CategoryNode {
    pub source_table: &'static str,
    pub source_id: i64,
    /// rodič v zlúčenom strome: `Some(-1)` = koreň stromu (doc 1019 §3);
    /// `None` = rodič nie je čitateľný (prasknutá väzba — hlásené
    /// menovito `mmex_dangling_ref`, uzol **nie je ticho filtrovaný**)
    pub parent_id: Option<i64>,
    /// zdrojová tabuľka rodiča (`CATEGORY_V1`); `None` pre korene
    pub parent_table: Option<&'static str>,
    /// hĺbka: koreň = 0; `None` = reťazec je prasknutý (dangling rodič)
    /// alebo obsahuje cyklus (`mmex_category_cycle`)
    pub depth: Option<usize>,
    /// `DELETEDTIME` neprázdny = kôš (D-09) — uzol sa mapuje, nikdy
    /// hard delete
    pub in_trash: bool,
}

/// WI 243: uzol stromu príjemcov `PAYEE_V1` (MMEX 1.9.0+ má príjemca
/// strom, koreň `-1`; karta WI 243). Hrany sú **ploché** `id → parent_id`
/// — žiadne `WITH RECURSIVE`, žiadne `OFFSET` (blokátor karty); hĺbka sa
/// počíta iteratívne v Ruste (zdieľaný kód `flat_tree_depths` s WI 241).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PayeeNode {
    pub source_id: i64,
    /// rodič v strome: `Some(-1)` = koreň (karta WI 243, doslovne);
    /// pri CHÝBAJÚCOM stĺpci `PARENTID` sú všetci príjemcovia korene
    /// (plochá zbierka WI 223 — prítomnosť stĺpca je HLÁSENÁ menovito
    /// `payee_hierarchy_absent`, NIE tichá domnienka)
    pub parent_id: Option<i64>,
    /// hĺbka: koreň = 0; `None` = reťazec je prasknutý (dangling rodič,
    /// menovito `mmex_dangling_ref`) alebo obsahuje cyklus (menovito
    /// `payee_parent_cycle`) — uzol **nie je ticho filtrovaný**
    pub depth: Option<usize>,
}

/// WI 247: **účtovná hlavička** `ACCOUNTLIST_V1` — `INITIALBAL` (počiatočný
/// zostatok = peniaze) v i64 **minor units** s mierkou zo zdroja (nikdy
/// `f64` — D-35; nikdy tiché `2` — WI 222), `ACCOUNTTYPE`/`STATUS`
/// hlásené **menovito** a kôš cez `DELETEDTIME` (D-09, nikdy hard delete).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AccountHead {
    pub source_id: i64,
    /// `INITIALBAL` v i64 minor units; `None` = hodnota nie je čitateľná
    /// (= menovitá `mmex_amount_unreadable` / `mmex_amount_overflow`) alebo
    /// mierka nie je zistená zo zdroja (= menovitá
    /// `account_initialbal_scale_missing`) — **nikdy tichá domnienka**;
    /// NULL = nevyplnené, žiadna hodnota na prevod
    pub initialbal_minor: Option<i64>,
    /// menovitý názov typu účtu (slovník doc 1019 §3.1, `account_type_name`);
    /// `None` = neznámy kód — menovito `account_type_unknown` s hodnotou,
    /// nikdy tichý predvolený typ (karta WI 247)
    pub account_type: Option<&'static str>,
    /// menovitý názov stavu účtu (doc 1019 §3.1: `Open`/`Closed`,
    /// `account_status_name`); `None` = neznámy kód — menovito
    /// `account_status_unknown` s hodnotou (skratky `""`/R/V/F/D patria
    /// transakcii, doc §3.2 ⚠), nikdy tichý predvolený stav
    pub account_status: Option<&'static str>,
    /// `DELETEDTIME` neprázdny = kôš (D-09) — účet sa mapuje a počíta
    /// v `TableCount.trash`, nikdy hard delete
    pub in_trash: bool,
}

/// WI 248: **nohy prevodu** medzi účtami — riadok s `TOACCOUNTID` a
/// `TOTRANSAMOUNT` (doc 1019 §3.2/§3.9; karta hovorí `TOAMOUNT` — stĺpec
/// zdroja je `TOTRANSAMOUNT`, defenzívne čítam aj `TOAMOUNT`, ak ho zdroj
/// má). Obe nohy sa prevádzajú na i64 **minor units** cez mierku
/// PRÍSLUŠNÉ meny: zdrojová noha = mena zdrojového účta
/// (`ACCOUNTLIST_V1.CURRENCYID` → `CURRENCYFORMATS_V1.SCALE`), cieľová
/// noha = `TOCURRENCYID` ak existuje, inak mena cieľového účta.
/// Nikdy `f64`/`double` (D-35), nikdy tiché `2` (WI 222).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TransferLeg {
    pub source_table: &'static str,
    pub source_id: i64,
    /// `TOACCOUNTID`; `None` = stĺpec chýba/NULL; `Some(-1)` = nevyplnené
    /// (doc 1019 §3) — NIE id, NIE dangling (karta g)
    pub to_account_id: Option<i64>,
    /// `TRANSAMOUNT` v i64 minor units meny ZDROJOVÉHO účta; `None` =
    /// neprevedené (mierka nezistená / mimo rozsahu — menovité kódy)
    pub from_minor: Option<i64>,
    /// `TOTRANSAMOUNT` v i64 minor units CIEĽOVEJ meny; `None` =
    /// neprevedené (neúplná noha / mierka nezistená =
    /// `transfer_toamount_scale_missing` / mimo rozsahu =
    /// `mmex_amount_overflow`) — nikdy tichá domnienka
    pub to_minor: Option<i64>,
    /// desatinné miesta ZDROJOVEJ nohy zo zdroja; `None` = mierka
    /// nezistená (menovitá `mmex_currency_missing`)
    pub from_decimals: Option<u32>,
    /// desatinné miesta CIEĽOVEJ nohy zo zdroja; `None` = mierka
    /// nečitateľná (menovitá `transfer_toamount_scale_missing`, karta e)
    pub to_decimals: Option<u32>,
    /// `DELETEDTIME` neprázdny = kôš (D-09) — riadok sa mapuje, nikdy
    /// hard delete
    pub in_trash: bool,
}

/// **WI 256:** štruktúrovaný **obsah** riadku rozdelenia
/// `SPLITTRANSACTIONS_V1` — report-only doplnok k počtom a sum-guardom
/// WI 244 (žiadny zápis, iba to, čo náhľad už číta). Sumy sú i64
/// **minor units** (D-35, nikdy `f64`, nikdy tiché `2` — WI 222).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SplitPreview {
    /// `SPLITTRANSID` (ID stĺpec zdroja, WI 242).
    pub source_id: i64,
    /// `TRANSID` — hlavička v `CHECKINGACCOUNT_V1`; položka existuje len
    /// pre riadok s **platným** TRANSID (prasknutý zostáva menovitý
    /// `mmex_dangling_ref`, D-135, do obsahu nepatrí).
    pub trans_id: i64,
    /// surové ID kategórie **tak, ako ho reportuje zdrojový model**
    /// (`category_model_shape`, WI 241): nový model `CATEGORYID`, starý
    /// `CATEGID`; `None` = stĺpec chýba/NULL; `Some(-1)` = nevyplnené
    /// (doc 1019 §3), NIE dangling.
    pub category_id: Option<i64>,
    /// surové `SUBCATEGID` (starý model CATEGID+SUBCATEGID, doc 1019 §2);
    /// `None` = stĺpec chýba/NULL; `Some(-1)` = nevyplnené.
    pub subcategory_id: Option<i64>,
    /// vyriešený názov kategórie: v starom modeli prednosť názov
    /// `SUBCATEGORY_V1`, inak `CATEGORY_V1`; `None` = ner resolvoiteľný
    /// (ID však ostáva prítomné vyššie — nikdy tiché zahodenie, D-135).
    pub category_name: Option<String>,
    /// `SPLITTRANSAMOUNT` v i64 minor units meny ZDROJOVÉHO účta
    /// (presne ako súčet WI 244: `CURRENCYID` účta → `CURRENCYFORMATS_V1
    /// .SCALE`); `None` = mierka nezistená (`split_scale_unknown`) alebo
    /// suma neprevedená (`mmex_amount_overflow`) — nikdy tichá domnienka.
    pub amount_minor: Option<i64>,
    /// `NOTES` schema-tolerantne (doc 1019 §3.3 stĺpec neuvádza → len ak
    /// ho zdroj má); `None` = stĺpec chýba / NULL.
    pub notes: Option<String>,
    /// `DELETEDTIME` neprázdny = kôš (D-09) — riadok je v obsahu so
    /// značkou koša, nikdy hard delete; existujúce počty sa nemenia.
    pub in_trash: bool,
}

/// **WI 256:** odkiaľ vzal pár prepojený `TRANSLINK_V1` mierku svojich
/// nôh — zrkadlí existujúce správanie WI 246 (mierka VŽDY zo zdroja,
/// nikdy tiché `2`, WI 222).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferScaleSource {
    /// mierka oboch nôh zistená zo zdroja: `ACCOUNTLIST_V1.CURRENCYID`
    /// nohy → `CURRENCYFORMATS_V1.SCALE` (vzor `account_decimals` WI 246)
    AccountCurrency,
    /// aspoň jedna noha nemá čitateľnú mierku zo zdroja
    /// (menovité `translink_scale_unknown`) — sumy sa neprevedú, nikdy
    /// tichá mierka `2`
    Unknown,
}

/// **WI 256:** štruktúrovaný **obsah** páru prenosu prepojeného
/// `TRANSLINK_V1` (`TransID`/`ToTransID`, WI 246) — report-only doplnok
/// k počtom a guardom `translink_amount_*`. Údaje nohy znovupoužívajú
/// mapy, ktoré sekcia WI 246/248 už číta (`txn_account`,
/// `txn_transamount_minor`, `account_decimals`) — žiadne druhé čítanie.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TransferPreview {
    /// `TransID` — noha „z“ (from-leg).
    pub trans_id: i64,
    /// `ToTransID` — noha „do“ (to-leg).
    pub to_trans_id: i64,
    /// `ACCOUNTID` nohy „z“; `None` = stĺpec chýba/NULL (riadok hlásí
    /// vlastnú menovitú chybu).
    pub from_account_id: Option<i64>,
    /// `ACCOUNTID` nohy „do“; `None` = stĺpec chýba/NULL.
    pub to_account_id: Option<i64>,
    /// `TRANSAMOUNT` nohy „z“ v i64 minor units meny jej účta; `None` =
    /// neprevedené (mierka nezistená / suma mimo rozsahu) — nikdy ticho.
    pub from_amount_minor: Option<i64>,
    /// `TRANSAMOUNT` nohy „do“ v i64 minor units meny jej účta; `None` =
    /// neprevedené — nikdy ticho.
    pub to_amount_minor: Option<i64>,
    /// surové `CURRENCYID` účta nohy „z“ (`-1` = nevyplnené, doc §3);
    /// `None` = účet nohy nie je čitateľný.
    pub from_currency_id: Option<i64>,
    /// surové `CURRENCYID` účta nohy „do“ (`-1` = nevyplnené); `None` =
    /// účet nohy nie je čitateľný.
    pub to_currency_id: Option<i64>,
    /// odkiaľ prišla mierka (zrkadlí WI 246): `account_currency` = obe
    /// nohy z `CURRENCYFORMATS_V1.SCALE` ich účtov, `unknown` = aspoň
    /// jedna bez čitateľnej mierky — nikdy tiché `2` (WI 222).
    pub scale_source_named: TransferScaleSource,
}

/// Počty za zdrojovou tabuľkou.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TableCount {
    pub source_table: &'static str,
    pub total: usize,
    pub mapped: usize,
    pub errors: usize,
    /// Riadky s `DELETEDTIME` (kôš, D-09) — mapujú sa, počítajú sa zvlášť.
    pub trash: usize,
}

/// Výsledok náhľadu: čo import urobí, bez zápisu.
#[derive(Serialize, Debug)]
pub struct MmbPreview {
    /// Identifikátor dávky (zadávavateľ; náhľad ho iba prenáša).
    pub batch: String,
    /// Hash identity zdrojovej DB (doc 1019 §4).
    pub source_fingerprint: String,
    pub db_version: i64,
    /// Počty v poradí mapovania (karta): kniha → … → nastavenia.
    pub counts: Vec<TableCount>,
    pub map_records: Vec<MapRecord>,
    pub roundings: Vec<RoundingNote>,
    pub errors: Vec<MapRowError>,
    pub warnings: Vec<String>,
    /// Tabuľky zdroja, ktoré zámerne NEimportujeme (doslovne: SETTING_V1,
    /// USAGE_V1; chýbajúce nepovinné tabuľky sa hlásia vo varovaniach).
    pub skipped_tables: Vec<&'static str>,
    /// WI 235: **počty riadkov** vecí, ktoré zámerne NEimportujeme —
    /// prítomnosť sa nesmie ticho prejsť. Položky: `SETTING_V1`,
    /// `USAGE_V1`, prípadne tabuľka `ACCESSINFO_V1` (defenzívne) a
    /// `ACCOUNTLIST_V1.ACCESSINFO` (počet riadkov s neprázdnu hodnotou
    /// stĺpca, doc 1019 §3.1). Počty idú iba z `SELECT COUNT(*)` /
    /// počítadla — **hodnoty sa nikdy nečítajú ani nevypisujú** (ani
    /// skrátené, ani hash).
    #[serde(with = "pair_counts")]
    pub skipped_row_counts: Vec<(&'static str, usize)>,
    /// Návratový počet riadkov `fin_import_map`, ktoré by zápis vytvoril.
    pub import_map_rows: usize,
    /// WI 237: menovité zhrnutie `REPEATS` nad `BILLSDEPOSITS_V1`
    /// (doc 1019 §3.9, kódy ⚠). Kľúč = menovité opakovanie (`monthly`),
    /// režim automatického vykonania (`exec:auto_confirm`),
    /// `unknown:<hrubá hodnota>` alebo `missing_column`; hodnota = počet
    /// riadkov. Nič sa netvrdí o neznámych kódoch — tie idú menovito do
    /// varovaní (`schedule_repeats_unknown`).
    #[serde(with = "pair_counts")]
    pub schedule_repeats_named: Vec<(String, usize)>,
    /// WI 239: **počty** cudzieho obsahu, ktorý sa nikdy nespúšťa ani
    /// nekompiluje — prítomnosť sa nesmie ticho prejsť. Položky:
    /// `REPORT_V1`, `ATTACHMENT_V1` (počet riadkov, `SELECT COUNT(*)`) a
    /// `PAYEE_V1.PATTERN`, `CUSTOMFIELD_V1.PROPERTIES` (počet riadkov
    /// `IS NOT NULL`, doslovne podľa karty). Jediný zdroj čísla je
    /// `COUNT(*)` — **hodnoty sa nikdy nečítajú do reportu** (ani dĺžka,
    /// ani hash, ani skrátený úryvok); menovité varovania
    /// (`report_content_never_executed`, `attachment_zip_missing`,
    /// `attachment_reftype_unverified`, `foreign_regex_requires_decision`)
    /// nesú iba počet.
    #[serde(with = "pair_counts")]
    pub never_executed_counts: Vec<(&'static str, usize)>,
    /// WI 241: rozpoznaný tvar kategóriového modelu zdroja — menovitý
    /// reťazec `legacy_subcategory_v1` (staré MMEX 1.4–1.7, doc 1019 §2
    /// ⚠ „od ktorej verzie“ neoverené), `parentid` (nové 1.8+, §3.5),
    /// `ambiguous` (OBOJE naraz — konflikt hlásený menovito, nikdy
    /// tichý výber) alebo `absent` (žiadna kategóriová tabuľka).
    pub category_model: &'static str,
    /// WI 241: JEDNOTNÝ strom kategórií (legacy aj PARENTID model). Hrany
    /// sú ploché `id → parent_id` počítané v Ruste — **bez `WITH
    /// RECURSIVE`, bez `OFFSET`** (blokátor karty). Prasknutí rodičia a
    /// cykly zostávajú v strome s `depth = None` a menovitou chybou,
    /// nikdy tichá filtrácia.
    pub category_tree: Vec<CategoryNode>,
    /// WI 243: rozpoznaný tvar stromu príjemcov — menovitý reťazec
    /// `parentid` (stĺpec `PAYEE_V1.PARENTID` existuje, MMEX 1.9.0+
    /// podľa karty) alebo `absent` (stĺpec CHÝBA — staršie MMEX; hlásené
    /// menovito `payee_hierarchy_absent`, NIE tichá domnienka; alebo
    /// `PAYEE_V1` vôbec nie je).
    pub payee_hierarchy: &'static str,
    /// WI 243: strom príjemcov počítaný PLOCHO (mapovanie `id → parent_id`
    /// v Ruste) — **bez `WITH RECURSIVE`, bez `OFFSET`** (blokátor karty).
    /// Prasknutí rodičia a cykly zostávajú v strome s `depth = None` a
    /// menovitou chybou (`mmex_dangling_ref` / `payee_parent_cycle`),
    /// nikdy tichá filtrácia.
    pub payee_tree: Vec<PayeeNode>,
    /// WI 247: účtovné hlavičky `ACCOUNTLIST_V1` — `INITIALBAL` v i64
    /// minor units s mierkou zo zdroja (nikdy `f64`, nikdy tiché `2`),
    /// `ACCOUNTTYPE`/`STATUS` menovito (`None` = neznámy kód hlásený
    /// menovito s hodnotou) a kôš cez `DELETEDTIME` (D-09).
    pub account_heads: Vec<AccountHead>,
    /// WI 248: nohy prevodu `TOACCOUNTID`/`TOTRANSAMOUNT` (karta hovorí
    /// `TOAMOUNT`) — obe nohy v i64 minor units cez mierku PRÍSLUŠNÉ
    /// meny (zdrojová noha: mena zdrojového účta; cieľová noha:
    /// `TOCURRENCYID` ak existuje, inak mena cieľového účta). Prítomnosť
    /// hlásená menovito `transfer_legs_present` s počtom; neúplná noha
    /// menovito `transfer_leg_incomplete`; prasknutý `TOACCOUNTID`
    /// menovito `mmex_dangling_ref` s ID (nie tichá filtrácia); `-1` =
    /// nevyplnené, NIE dangling; cieľová noha bez čitateľnej mierky
    /// menovito `transfer_toamount_scale_missing` (nikdy tiché `2`);
    /// mimo rozsahu menovito `mmex_amount_overflow`. Náhľad nič
    /// nespája ani nezapisuje (iba SELECT).
    pub transfer_legs: Vec<TransferLeg>,
    /// **WI 256:** štruktúrovaný obsah riadkov rozdelenia
    /// (`SPLITTRANSACTIONS_V1`) — report-only, aditívne k počtom a
    /// sum-guardom WI 244 (ktoré sa **nemenia**). Jedna položka za
    /// riadok s platným `TRANSID`; kôš je v obsahu s `in_trash = true`;
    /// sumy v i64 minor units (nikdy `f64`, nikdy tiché `2`).
    pub splits_preview: Vec<SplitPreview>,
    /// **WI 256:** štruktúrovaný obsah párov prenosu prepojených
    /// `TRANSLINK_V1` (`TransID`/`ToTransID`, WI 246) — report-only,
    /// aditívne k počtom a guardom `translink_amount_*` (ktoré sa
    /// **nemenia**). Sumy oboch nôh v i64 minor units, mierka menovito
    /// (`scale_source_named`), nikdy tiché `2`.
    pub transfers_preview: Vec<TransferPreview>,
}

/// **WI 251:** serde helper pre `MmbPreview`. Zoznam dvojíc `(meno, počet)`
/// ide do JSON ako pole objektov `{"name": …, "count": …}`, nie ako pole
/// anonymných dvojprvkových polí — REST náhľadu je kontrakt, nie Debug
/// replia. Pomenuje teda aj to, čo karta menuje (`SETTING_V1`, `monthly`,
/// `REPORT_V1`), a počet ponecháva číslom.
mod pair_counts {
    use serde::ser::SerializeSeq;
    use serde::Serialize;

    #[derive(Serialize)]
    struct NamedCount<'a, K> {
        name: &'a K,
        count: &'a usize,
    }

    pub fn serialize<S, K>(pairs: &[(K, usize)], ser: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
        K: Serialize,
    {
        let mut seq = ser.serialize_seq(Some(pairs.len()))?;
        for (name, count) in pairs {
            seq.serialize_element(&NamedCount { name, count })?;
        }
        seq.end()
    }
}

/// WI 241: tvar kategóriového modelu zdroja (doc 1019 §2/§3.5).
/// **ZDIEĽANÝ rozpoznávací kód** — volá ho sekcia 6 (kategórie, WI 241)
/// aj rozpočtová vetva WI 233 (`budget_category_model_ambiguous`);
/// rozpoznávanie sa nekopíruje, jeden zdroj pravdy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryModelShape {
    /// `SUBCATEGORY_V1` prítomná, `CATEGORY_V1` bez `PARENTID` — staré
    /// MMEX 1.4–1.7 (doc 1019 §2; ⚠ „od ktorej verzie“ NEoverené, WI 216
    /// nemá MMEX fixtúru → menovitý predpoklad z docu, nie overená pravda)
    LegacySubcategory,
    /// `CATEGORY_V1` s `PARENTID`, `SUBCATEGORY_V1` chýba — model 1.8+
    /// (doc 1019 §3.5)
    ParentId,
    /// OBOJE naraz — konflikt; model sa **nesmie ticho vybrať**, hlási sa
    /// menovito (`category_model_ambiguous` / WI 233 `budget_...`)
    Ambiguous,
    /// žiadna kategóriová štruktúra v zdroji
    Absent,
}

impl CategoryModelShape {
    pub fn label(self) -> &'static str {
        match self {
            CategoryModelShape::LegacySubcategory => "legacy_subcategory_v1",
            CategoryModelShape::ParentId => "parentid",
            CategoryModelShape::Ambiguous => "ambiguous",
            CategoryModelShape::Absent => "absent",
        }
    }
}

/// Jediný rozpoznávací kód tvaru kategóriového modelu (WI 241 + WI 233).
pub fn category_model_shape(
    has_subcategory_table: bool,
    category_has_parentid: bool,
) -> CategoryModelShape {
    match (has_subcategory_table, category_has_parentid) {
        (true, false) => CategoryModelShape::LegacySubcategory,
        (false, true) => CategoryModelShape::ParentId,
        (true, true) => CategoryModelShape::Ambiguous,
        (false, false) => CategoryModelShape::Absent,
    }
}

/// WI 243: **ZDIEĽANÝ PLOCHÝ výpočet hĺbky stromu** — mapovanie
/// `id → parent_id` v Ruste, iteratívna prechádzka reťazcom rodičov
/// s memoizáciou. Žiadne `WITH RECURSIVE`, žiadny `OFFSET` (blokátor
/// karty; používa ho sekcia 6 kategórií WI 241 aj sekcia 5 príjemcov
/// WI 243 — prechádzka sa nekopíruje). Walk **vždy končí** — memoizácia
/// plus nález cyklu v aktuálnej ceste. Vráti `(hĺbky, uzly_s_cyklom)` —
/// hĺbka `None` = reťazec je prasknutý (dangling rodič, `broken_parent`
/// alebo rodič mimo `node_set`) alebo obsahuje cyklus. Menovitú chybu
/// hlási VOLAJÚCI vlastným kódom (D-64: `mmex_category_cycle` pre
/// kategórie, `payee_parent_cycle` pre príjemcov) — helper nerozhoduje.
fn flat_tree_depths<K>(
    node_set: &HashSet<K>,
    parent_of: &HashMap<K, Option<K>>,
    broken_parent: &HashSet<K>,
) -> (HashMap<K, Option<usize>>, Vec<K>)
where
    K: std::hash::Hash + Eq + Copy + Ord,
{
    let mut depth_memo: HashMap<K, Option<usize>> = HashMap::new();
    let mut cycle_nodes: Vec<K> = Vec::new();
    for k in node_set.iter().copied() {
        if depth_memo.contains_key(&k) {
            continue;
        }
        let mut path: Vec<K> = Vec::new();
        let mut cur = k;
        let mut base: Option<usize> = None;
        let mut broken = false;
        loop {
            if let Some(cached) = depth_memo.get(&cur).copied() {
                base = cached;
                break;
            }
            if path.contains(&cur) {
                broken = true;
                break;
            }
            if broken_parent.contains(&cur) {
                // uzol s nečitateľným rodičom — prasknutá väzba, NIE koreň
                broken = true;
                break;
            }
            match parent_of.get(&cur) {
                // uzol bez rodiča (koreň, `parent_id = -1`) → hĺbka 0
                None | Some(None) => {
                    base = Some(0);
                    break;
                }
                Some(Some(pk)) => {
                    if !node_set.contains(pk) {
                        // prasknutý rodič — chyba už hlásená pri čítaní
                        broken = true;
                        break;
                    }
                    path.push(cur);
                    cur = *pk;
                }
            }
        }
        if broken {
            // WI 245 (review #2956 N2): chyba je PER UZOL LEŽIACI NA CYKLE,
            // nie len pre uzol, kde prechádzka cyklus odhalila. Uzly, ktoré do
            // cyklu LEN vedú (sú v `path` PRED začiatkom cyklu), dostanú
            // hĺbku None bez cyklovej chyby; uzol nikdy nie je ticho filtrovaný.
            if let Some(cycle_start) = path.iter().position(|k| *k == cur) {
                cycle_nodes.extend(path[cycle_start..].iter().copied());
            }
            depth_memo.insert(cur, None);
            for ck in &path {
                depth_memo.insert(*ck, None);
            }
        } else {
            depth_memo.insert(cur, base);
            for (i, ck) in path.iter().rev().enumerate() {
                depth_memo.insert(*ck, base.map(|d| d + 1 + i));
            }
        }
    }
    // WI 527: uzly cyklov sa zbierajú z iterácie cez `HashSet` (poradie
    // náhodné per inštancia) a volajúci ich vpisujú do `p.errors`
    // (`payee_parent_cycle` / `mmex_category_cycle`) — poradie errors by
    // medzi behmi téhož kódu skákalo. Zoradíme; obsah (vrátane prípadných
    // duplicit jedného cyklu) sa nemení.
    cycle_nodes.sort();
    (depth_memo, cycle_nodes)
}

// ---------------------------------------------------------------------------
// Pomocné čítačky (schema-tolerantné: staršie verzie majú menej stĺpcov)
// ---------------------------------------------------------------------------

/// Dátum MMEX: `YYYY-MM-DD` alebo `YYYY-MM-DDTHH:MM:SS` (doc 1019 §3).
fn valid_mmex_date(s: &str) -> bool {
    let b = s.as_bytes();
    let date_ok = b.len() >= 10
        && b.iter().enumerate().take(10).all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        });
    if !date_ok {
        return false;
    }
    // Poznámka N1 (review #2730): samotný tvar stačí málo — `2026-13-45` by
    // prešiel a náhľad by ukázal dátum, ktorý zápisový rez zamietne. Rozsah
    // (mesiac 1..=12, deň podľa mesiaca, prestupný rok) je tu preto už teraz.
    let month = u32::from(b[5] - b'0') * 10 + u32::from(b[6] - b'0');
    let day = u32::from(b[8] - b'0') * 10 + u32::from(b[9] - b'0');
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let year = u32::from(b[0] - b'0') * 1000
        + u32::from(b[1] - b'0') * 100
        + u32::from(b[2] - b'0') * 10
        + u32::from(b[3] - b'0');
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if leap {
                29
            } else {
                28
            }
        }
    };
    if day > days_in_month {
        return false;
    }
    if b.len() == 10 {
        return true;
    }
    // Časová časť `HH:MM:SS` (MMEX 1.8+): dvojbodky sú na pozíciách 2 a 5,
    // inak samé číslice. Pôvodná kontrola mala `:` len na pozícii 2 a tým
    // odmietla aj platné `2026-06-15T14:30:00` — chytil to test
    // `platne_datumy_vratane_prestupneho_roka_prejdu` (job 20801).
    b.len() == 19
        && b[10] == b'T'
        && b[11..].iter().enumerate().all(|(i, c)| {
            if i == 2 || i == 5 {
                *c == b':'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// Povolene `STATUS` skratky (doc 1019 §3.2: `""`/R/V/F/D).
fn valid_status(s: &str) -> bool {
    matches!(s, "" | "R" | "V" | "F" | "D")
}

// ---------------------------------------------------------------------------
// WI 247: ACCOUNTLIST_V1 — ACCOUNTTYPE a STATUS hlásené MENOVITO
// (slovník doc 1019 §3.1; neznámy kód hlásí volajúca strana menovito
// s hodnotou, nikdy tichý predvolený typ — D-64)
// ---------------------------------------------------------------------------

/// Menovité mapovanie `ACCOUNTLIST_V1.ACCOUNTTYPE` — slovník doc 1019
/// §3.1: `Cash, Checking, Term, Investment, Credit Card, Loan, Asset,
/// Shares` (`Shares` = starý akciový účet, §3.13). Vlastné typy od 1.9.3
/// majú v docu „⚠ overiť uloženie“ a MMEX fixtúra (WI 216: 8 slotov
/// manifestu prázdnych) chýba → **hocičo mimo slovníka je `None`** a
/// volajúca strana MUSÍ hlásiť `account_type_unknown` s hodnotou, nikdy
/// tichý predvolený typ (karta WI 247).
pub fn account_type_name(s: &str) -> Option<&'static str> {
    match s {
        "Cash" => Some("cash"),
        "Checking" => Some("checking"),
        "Term" => Some("term"),
        "Investment" => Some("investment"),
        "Credit Card" => Some("credit_card"),
        "Loan" => Some("loan"),
        "Asset" => Some("asset"),
        "Shares" => Some("shares"),
        _ => None,
    }
}

/// Menovité mapovanie `ACCOUNTLIST_V1.STATUS` — doc 1019 §3.1 uvádza
/// pre účet `Open`/`Closed`. Skratky `""`/`R`/`V`/`F`/`D` sú STATUS
/// **transakcie** (`valid_status`, doc §3.2 ⚠), nie účtu — karta WI 247
/// ich spomína pri `ACCOUNTLIST_V1`, ale zdroj pravdy je doc: neznámu
/// hodnotu (vrátane skratiek) volajúca strana hlási menovito
/// `account_status_unknown` s hodnotou, nikdy tichý predvolený stav.
/// ⚠ pre MMEX fixtúru (WI 216).
pub fn account_status_name(s: &str) -> Option<&'static str> {
    match s {
        "Open" => Some("open"),
        "Closed" => Some("closed"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// WI 237: REPEATS kódy MENOVITO (doc 1019 §3.9 — každý kód „⚠ overiť“)
// ---------------------------------------------------------------------------

/// Menovité mapovanie základného kódu opakovania (`REPEATS % 100`,
/// doc 1019 §3.9): 0 žiadne, 1 týždenne, 2 každé 2 týždne, 3 mesačne,
/// 4 každé 2 mesiace, 5 štvrťročne, 6 polročne, 7 ročne, 8 každé 4
/// mesiace, 9 každé 4 týždne, 10 denne, 11 o N dní, 12 o N mesiacov,
/// 13 každých N dní, 14 každých N mesiacov, 15 mesačne posledný deň,
/// 16 mesačne posledný pracovný deň.
///
/// **⚠ Všetkých 17 kódov je v docu „overiť“ a bez MMEX fixtúry (WI 216:
/// 8 slotov manifestu prázdnych) overené nie sú** — toto je menovitý
/// predpoklad z doc 1019, nie overená pravda; náhľad to hlási
/// `schedule_repeats_unverified`. `None` = kód mimo docu → volajúca
/// strana MUSÍ hlásiť `schedule_repeats_unknown`, nikdy tichá domnienka.
pub fn schedule_repeat_name(code: i64) -> Option<&'static str> {
    Some(match code {
        0 => "none",
        1 => "weekly",
        2 => "bi_weekly",
        3 => "monthly",
        4 => "every_2_months",
        5 => "quarterly",
        6 => "half_yearly",
        7 => "yearly",
        8 => "every_4_months",
        9 => "every_4_weeks",
        10 => "daily",
        11 => "in_n_days",
        12 => "in_n_months",
        13 => "every_n_days",
        14 => "every_n_months",
        15 => "monthly_last_day",
        16 => "monthly_last_workday",
        _ => return None,
    })
}

/// Menovitý režim automatického vykonania z `REPEATS / 100` (doc 1019
/// §3.9: „+100 / +200 = režim automatického vykonania (s potvrdením /
/// potichu) ⚠ overiť“). `None` = režim mimo docu → `schedule_repeats_unknown`.
pub fn schedule_exec_mode_name(mode: i64) -> Option<&'static str> {
    Some(match mode {
        0 => "exec_none",
        1 => "exec_auto_confirm",
        2 => "exec_auto_silent",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Náhľad
// ---------------------------------------------------------------------------

/// Náhľad bez zápisu: počty, mapovacie záznamy, report zaokrúhlení,
/// varovania. **Nezapisuje nikam** — zdroj je read-only (WI 217) a tento
/// modul posiela iba `SELECT`.
pub fn preview_mmb(file: &MmbFile, batch: &str) -> MmbPreview {
    let conn = file.connection();
    let mut p = MmbPreview {
        batch: batch.to_string(),
        source_fingerprint: fingerprint(file),
        db_version: file.probe.db_version,
        counts: Vec::new(),
        map_records: Vec::new(),
        roundings: Vec::new(),
        errors: Vec::new(),
        warnings: file.probe.warnings.clone(),
        skipped_tables: vec!["SETTING_V1", "USAGE_V1"],
        skipped_row_counts: Vec::new(),
        import_map_rows: 0,
        schedule_repeats_named: Vec::new(),
        never_executed_counts: Vec::new(),
        category_model: CategoryModelShape::Absent.label(),
        category_tree: Vec::new(),
        payee_hierarchy: "absent",
        payee_tree: Vec::new(),
        account_heads: Vec::new(),
        transfer_legs: Vec::new(),
        splits_preview: Vec::new(),
        transfers_preview: Vec::new(),
    };
    let mut next_target: HashMap<&'static str, i64> = HashMap::new();
    let mut propose =
        |target: &'static str, out: &mut Vec<MapRecord>, src: &'static str, id: i64| {
            let n = next_target.entry(target).or_insert(0);
            *n += 1;
            out.push(MapRecord {
                source_table: src,
                source_id: id,
                target_table: target,
                proposed_target_id: *n,
            });
        };

    // --- 0) kniha: INFOTABLE_V1 (schema-agnosticky, WI 217) ---------------
    let info = read_infotable(conn);
    let book_name = info
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("USERNAME"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    p.counts.push(TableCount {
        source_table: "INFOTABLE_V1",
        total: info.len(),
        mapped: 0, // fin_book + fin_book_setting (len vybrané kľúče) — až zápis
        errors: 0,
        trash: 0,
    });
    if book_name.is_empty() {
        p.warnings
            .push("infotable_no_username: názov knihy nezistený z INFOTABLE_V1".to_string());
    }

    // --- 1) účty: ACCOUNTLIST_V1 → fin_account -----------------------------
    // (meny potrebujeme skôr, než účty vyžadujú CURRENCYID — čítame obe,
    //  poradie výstupu drží kartu: účty pred menami)
    // WI 247 (karta, doslovne): (a) `INITIALBAL` = počiatočný zostatok =
    // peniaze → i64 minor units cez mierku zo zdroja (nikdy `f64` — D-35;
    // účet bez čitateľnej mierky = menovitý `account_initialbal_scale_missing`,
    // NIE tiché `2`); (b) `ACCOUNTTYPE`/`STATUS` sa HLÁSIA menovito —
    // neznámy kód = `account_type_unknown` / `account_status_unknown`
    // s hodnotou, nikdy tichý predvolený typ; (c) `DEFAULTACCOUNTID`/
    // `DEFAULTCURRENCYID` z `INFOTABLE_V1` menovito + `mmex_dangling_ref`
    // s ID; (d) `CUSTONLINEID`/`CUSTONLINENAME`/`CUSTONLINECATID` =
    // `account_online_fields_not_imported`, hodnoty sa NIKDY nečítajú
    // (vzor `payee_online_fields_not_imported` WI 243); (e) kôš cez
    // `DELETEDTIME` (D-09), nikdy hard delete.
    let currencies = read_currencies(conn, &mut p); // CURRENCYFORMATS_V1
    let mut account_decimals: HashMap<i64, u32> = HashMap::new();
    let mut account_rows: Vec<(i64, i64)> = Vec::new(); // (accountid, currencyid)
                                                        // WI 247 (d): prítomnosť online stĺpcov zisťujem zo schémy zdroja
                                                        // (`table_columns` = `LIMIT 0`, číta iba hlavičku výsledku, žiadne
                                                        // bunky) — hodnoty sa nikdy nečítajú (vzor WI 243).
    let account_online_cols: Vec<String> = table_columns(conn, "ACCOUNTLIST_V1")
        .map(|c| {
            c.iter()
                .filter(|n| {
                    ["CUSTONLINEID", "CUSTONLINENAME", "CUSTONLINECATID"]
                        .into_iter()
                        .any(|w| n.eq_ignore_ascii_case(w))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        let mut heads: Vec<AccountHead> = Vec::new();
        // WI 235: agregovaný POČET riadkov s neprázdnu hodnotou stĺpca
        // ACCESSINFO — report nesmie obsahovať hodnotu, len číslo.
        let mut accessinfo_rows = 0usize;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut acct_id_col = false;
        if let Some(rows) = rows_of(conn, "ACCOUNTLIST_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "ACCOUNTLIST_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "ACCOUNTLIST_V1", e, &mut acct_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                // CURRENCYID → mierka VŽDY zo zdroja
                let cur_idx = col_idx(&row, "CURRENCYID");
                let cur_id = cur_idx.and_then(|i| cell_i64(&row, i)).unwrap_or(-1);
                account_rows.push((id, cur_id));
                let decimals = currencies.get(&cur_id).and_then(|c| c.decimals);
                let mut head = AccountHead {
                    source_id: id,
                    initialbal_minor: None,
                    account_type: None,
                    account_status: None,
                    in_trash: false,
                };
                // ACCESSINFO: neimportovať (často heslá) — len varovanie
                if let Some(i) = col_idx(&row, "ACCESSINFO") {
                    if cell_text(&row, i).is_some_and(|s| !s.trim().is_empty()) {
                        accessinfo_rows += 1;
                        p.warnings.push(format!(
                            "account_accessinfo_skipped: ACCOUNTLIST_V1 id={id} má ACCESSINFO — neimportuje sa (doc 1019 §3.1: často heslá)"
                        ));
                    }
                }
                // WI 247 (b): ACCOUNTTYPE menovito — slovník doc 1019 §3.1;
                // neznámy kód (vrátane vlastných typov 1.9.3, ⚠ uloženie
                // neoverené) hlásim s hodnotou, NIE tichý predvolený typ.
                let acct_type = col_idx(&row, "ACCOUNTTYPE")
                    .and_then(|i| cell_text(&row, i))
                    .map(|s| s.trim().to_string());
                head.account_type = match acct_type.as_deref() {
                    Some(t) => match account_type_name(t) {
                        Some(n) => Some(n),
                        None => {
                            p.warnings.push(format!(
                                "account_type_unknown: ACCOUNTLIST_V1 id={id} ACCOUNTTYPE '{t}' nie je v slovníku doc 1019 §3.1 (Cash, Checking, Term, Investment, Credit Card, Loan, Asset, Shares; vlastné typy 1.9.3 ⚠ uloženie neoverené, WI 216 bez fixtúry) — hlásim menovito s hodnotou, NIE tichý predvolený typ (karta WI 247)"
                            ));
                            None
                        }
                    },
                    None => {
                        p.warnings.push(format!(
                            "account_type_unknown: ACCOUNTLIST_V1 id={id} nemá čitateľný ACCOUNTTYPE — hlásim menovito, NIE tichý predvolený typ (karta WI 247)"
                        ));
                        None
                    }
                };
                // WI 247 (b): STATUS účtu menovito — doc 1019 §3.1 pre účet
                // uvádza Open/Closed; skratky ""/R/V/F/D sú STATUS
                // transakcie (§3.2 ⚠), nie účtu → neznáma hodnota vrátane
                // skratiek je menovitá s hodnotou, nikdy tichý predvolený
                // stav. ⚠ pre MMEX fixtúru.
                let acct_status = col_idx(&row, "STATUS")
                    .and_then(|i| cell_text(&row, i))
                    .map(|s| s.trim().to_string());
                head.account_status = match acct_status.as_deref() {
                    Some(s) => match account_status_name(s) {
                        Some(n) => Some(n),
                        None => {
                            p.warnings.push(format!(
                                "account_status_unknown: ACCOUNTLIST_V1 id={id} STATUS '{s}' nie je v Open/Closed (doc 1019 §3.1); skratky \"\"/R/V/F/D patria STATUS transakcie (§3.2 ⚠), nie účtu — hlásim menovito s hodnotou, NIE tichý predvolený stav (karta WI 247)"
                            ));
                            None
                        }
                    },
                    None => {
                        p.warnings.push(format!(
                            "account_status_unknown: ACCOUNTLIST_V1 id={id} nemá čitateľný STATUS — hlásim menovito, NIE tichý predvolený stav (karta WI 247)"
                        ));
                        None
                    }
                };
                // WI 247 (a): INITIALBAL = peniaze → i64 minor units cez
                // mierku zo zdroja (D-35: nikdy f64 vo výstupe; WI 222:
                // nikdy tiché 2). Mierka nezistená = menovitý
                // account_initialbal_scale_missing (vzor
                // mmex_currency_missing); hodnota mimo i64 =
                // mmex_amount_overflow; nečitateľná = mmex_amount_unreadable
                // (D-64). NULL = nevyplnené, žiadna hodnota na prevod.
                if let Some(i) = col_idx(&row, "INITIALBAL") {
                    match (cell_f64(&row, i), decimals) {
                        (Some(v), Some(d)) => match to_minor_units(v, d) {
                            Some((minor, delta_e6)) => {
                                head.initialbal_minor = Some(minor);
                                if delta_e6 != 0 {
                                    p.roundings.push(RoundingNote {
                                        source_table: "ACCOUNTLIST_V1",
                                        source_id: id,
                                        column: "INITIALBAL",
                                        raw: cell_text(&row, i).unwrap_or_else(|| v.to_string()),
                                        minor_units: minor,
                                        delta_e6,
                                    });
                                }
                            }
                            None => {
                                errors += 1;
                                p.errors.push(MapRowError {
                                    source_table: "ACCOUNTLIST_V1",
                                    source_id: id,
                                    code: "mmex_amount_overflow",
                                    detail: format!(
                                        "INITIALBAL {v} mimo rozsahu i64 minor units pri mierke {} desatinných miest (karta WI 247; zaokrúhlenie je len half_away_from_zero, f64 záchrana neexistuje)",
                                        d
                                    ),
                                });
                            }
                        },
                        (Some(_), None) => {
                            errors += 1;
                            p.errors.push(MapRowError {
                                source_table: "ACCOUNTLIST_V1",
                                source_id: id,
                                code: "account_initialbal_scale_missing",
                                detail: format!(
                                    "CURRENCYID={cur_id} nemá čitateľnú mierku v CURRENCYFORMATS_V1 — INITIALBAL účtu id={id} sa NEPREVEDIE na minor units; tichá mierka 2 je zakázaná (WI 222; karta WI 247, vzor mmex_currency_missing)"
                                ),
                            });
                        }
                        (None, _) => {
                            if cell_text(&row, i).is_some_and(|s| !s.trim().is_empty()) {
                                errors += 1;
                                p.errors.push(MapRowError {
                                    source_table: "ACCOUNTLIST_V1",
                                    source_id: id,
                                    code: "mmex_amount_unreadable",
                                    detail: "INITIALBAL nie je čitateľná ako číslo (karta WI 247; vzor mmex_amount_unreadable WI 223)".to_string(),
                                });
                            }
                            // NULL INITIALBAL = nevyplnené (doc 1019 §3) —
                            // žiadna hodnota na prevod; účet sa mapuje ďalej
                        }
                    }
                }
                // WI 247 (e): kôš (D-09) — DELETEDTIME (doc §3.1 ho neuvádza
                // → čítam schema-tolerantne, len ak v zdroji je; vzory
                // WI 237/241/244) → účet sa mapuje a počíta samostatne,
                // nikdy hard delete.
                let in_trash = col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty());
                if in_trash {
                    trash += 1;
                }
                head.in_trash = in_trash;
                propose("fin_account", &mut p.map_records, "ACCOUNTLIST_V1", id);
                mapped += 1;
                heads.push(head);
            }
        }
        p.counts.push(TableCount {
            source_table: "ACCOUNTLIST_V1",
            total,
            mapped,
            errors,
            trash,
        });
        p.account_heads = heads;
        // WI 235 (karta): prítomnosť ACCESSINFO je HLÁSENÁ menovito a
        // počtom riadkov, nie ticho preskočená. Report nesmie obsahovať
        // hodnotu — ani skrátenú, ani hash (doc 1019 §3.1: „často heslá!“).
        if accessinfo_rows > 0 {
            p.skipped_row_counts
                .push(("ACCOUNTLIST_V1.ACCESSINFO", accessinfo_rows));
            p.warnings.push(format!(
                "accessinfo_not_imported: ACCOUNTLIST_V1.ACCESSINFO — {accessinfo_rows} riadkov s hodnotou sa NEimportuje predvolene (doc 1019 §3.1: prístupové údaje, často heslá!); report obsahuje iba tento počet — hodnoty sa nevypisujú ani nesčítavajú do samostatného hashu"
            ));
        }
        // WI 247 (d): online-banking stĺpce hlásené menovito — IBA prítomnosť
        // stĺpcov; hodnoty sa nikdy nečítajú a NIKDY neimportujú
        // (vzor payee_online_fields_not_imported WI 243; doc §3.1 ich
        // neuvádza → schema-tolerantné zistenie).
        if !account_online_cols.is_empty() {
            p.warnings.push(format!(
                "account_online_fields_not_imported: ACCOUNTLIST_V1 obsahuje stĺpce {} — online-banking polia (karta WI 247: NEimportovať); doc 1019 §3.1 ich neuvádza → zisťujem IBA prítomnosť stĺpcov (LIMIT 0), hodnoty sa nikdy nečítajú (vzor payee_online_fields_not_imported WI 243)",
                account_online_cols.join(", ")
            ));
        }
    }
    for (acc, cur) in &account_rows {
        match currencies.get(cur).and_then(|c| c.decimals) {
            Some(d) => {
                account_decimals.insert(*acc, d);
            }
            None => {
                p.errors.push(MapRowError {
                    source_table: "ACCOUNTLIST_V1",
                    source_id: *acc,
                    code: "mmex_currency_missing",
                    detail: format!(
                        "CURRENCYID={cur} nie je v CURRENCYFORMATS_V1 — mierku neviem určiť zo zdroja; tichá mierka 2 je zakázaná (WI 222)"
                    ),
                });
            }
        }
    }
    // WI 232: množina ID účtov pre kontrolu referencií (HELDAT, Bank Account)
    let account_ids: HashSet<i64> = account_rows.iter().map(|(a, _)| *a).collect();
    // WI 256: `účet → CURRENCYID` pre `transfers_preview` — surové ID zo
    // zdroja (`-1` = nevyplnené, doc 1019 §3); data už prečítané v
    // sekcii účtov, žiadne druhé čítanie.
    let account_currency: HashMap<i64, i64> = account_rows.iter().copied().collect();

    // WI 247 (c): DEFAULTACCOUNTID / DEFAULTCURRENCYID z INFOTABLE_V1 sa
    // HLÁSIA menovito `infotable_default_account` / `infotable_default_currency`
    // a ak ukazujú na neexistujúci účet/menu, je to menovitá chyba
    // `mmex_dangling_ref` s ID (D-64), NIE tichá filtrácia. Presné názvy
    // kľúčov sú v doc 1019 §3.8 „⚠ overiť presné kľúče na fixtures“ a
    // MMEX fixtúra (WI 216: 8 slotov prázdnych) chýba → hlásim, čo zdroj
    // obsahuje, nikdy tichú domnienku. `-1` = nevyplnené (doc §3).
    {
        let mut infotable_dangling = 0usize;
        for (key, code) in [
            ("DEFAULTACCOUNTID", "infotable_default_account"),
            ("DEFAULTCURRENCYID", "infotable_default_currency"),
        ] {
            let Some((_, v)) = info.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)) else {
                continue;
            };
            match v.trim().parse::<i64>() {
                Ok(-1) => p.warnings.push(format!(
                    "{code}: INFOTABLE_V1 kľúč {key} = -1 → nevyplnené (doc 1019 §3: -1 typicky = nevyplnené); žiadny predvolený cieľ nie je nastavený (karta WI 247)"
                )),
                Ok(idv) => {
                    p.warnings.push(format!(
                        "{code}: INFOTABLE_V1 kľúč {key} = {idv} — hlásim menovito (karta WI 247); názov kľúča je doc 1019 §3.8 ⚠ (neoverené bez MMEX fixtúry WI 216)"
                    ));
                    let (exists, target): (bool, &str) = if key == "DEFAULTACCOUNTID" {
                        (account_ids.contains(&idv), "ACCOUNTLIST_V1")
                    } else {
                        (currencies.contains_key(&idv), "CURRENCYFORMATS_V1")
                    };
                    if !exists {
                        infotable_dangling += 1;
                        p.errors.push(MapRowError {
                            source_table: "INFOTABLE_V1",
                            source_id: idv,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "{key}={idv} nie je v {target} — predvolený ukazovateľ väzí na neexistujúci záznam (karta WI 247; D-64 menovito s ID, nie ticho)"
                            ),
                        });
                    }
                }
                Err(_) => p.warnings.push(format!(
                    "{code}: INFOTABLE_V1 kľúč {key} má nečitateľnú hodnotu — nedá sa previesť ani overiť; hlásim menovito, NIE tiché ignorovanie (karta WI 247)"
                )),
            }
        }
        if infotable_dangling > 0 {
            if let Some(i) = p
                .counts
                .iter()
                .position(|c| c.source_table == "INFOTABLE_V1")
            {
                p.counts[i].errors += infotable_dangling;
            }
        }
    }

    // WI 233: miera rozpočtov = základná mena knihy — `INFOTABLE_V1` kľúč
    // `BASECURRENCYID` (doc 1019 §3.7/§3.8 ⚠ overiť kľúč) →
    // `CURRENCYFORMATS_V1.SCALE`. Nedá sa určiť zo zdroja = menovité
    // varovanie v sekcii 8/9; tichá mierka `2` je zakázaná (WI 222).
    let base_currency_id: Option<i64> = info
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("BASECURRENCYID"))
        .and_then(|(_, v)| v.trim().parse::<i64>().ok());
    let base_decimals: Option<u32> =
        base_currency_id.and_then(|c| currencies.get(&c).and_then(|c| c.decimals));

    // --- 2) meny/kurzy: CURRENCYFORMATS_V1 → fin_currency,
    //        CURRENCYHISTORY_V1 → fin_rate_history (zhoda podľa ISO až zápis)
    // WI 527: `currencies` je `BTreeMap` → táto iterácia beží vzostupne
    // podľa CURRENCYID, takže poradie `map_records` aj per-cieľové
    // `proposed_target_id` sú byte-identické medzi behmi téhož kódu
    // (stráž: tests/finance_wi527_mmex_currencyformats_deterministic.rs).
    for (id, c) in &currencies {
        if c.decimals.is_some() {
            propose(
                "fin_currency",
                &mut p.map_records,
                "CURRENCYFORMATS_V1",
                *id,
            );
        }
    }
    p.counts.push(TableCount {
        source_table: "CURRENCYFORMATS_V1",
        total: currencies.len(),
        mapped: currencies
            .iter()
            .filter(|(_, c)| c.decimals.is_some())
            .count(),
        errors: currencies
            .iter()
            .filter(|(_, c)| c.decimals.is_none())
            .count(),
        trash: 0,
    });
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        if let Some(rows) = rows_of(conn, "CURRENCYHISTORY_V1", &mut p) {
            for row in rows {
                total += 1;
                if let Some(id) = cell_i64(&row, 0) {
                    propose(
                        "fin_rate_history",
                        &mut p.map_records,
                        "CURRENCYHISTORY_V1",
                        id,
                    );
                    mapped += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "CURRENCYHISTORY_V1",
            total,
            mapped,
            errors: 0,
            trash: 0,
        });
    }

    // --- 3) transakcie: CHECKINGACCOUNT_V1 → fin_transaction ---------------
    // WI 232: ID transakcií + ich účet potrebujú neskoršie referencie
    // (SHAREINFO/TRANSLINK CHECKINGACCOUNTID, CUSTOMFIELDDATA Transaction).
    let mut txn_ids: HashSet<i64> = HashSet::new();
    let mut txn_account: HashMap<i64, i64> = HashMap::new();
    // WI 244: TRANSID → `TRANSAMOUNT` hlavičky v i64 minor units (súčet
    // splitov sa porovnáva s ňou; nikdy f64 — D-35)
    let mut txn_transamount_minor: HashMap<i64, i64> = HashMap::new();
    // WI 248 (karta c): množina účtov pre kontrolu `TOACCOUNTID` —
    // prasknutá väzba = menovitý mmex_dangling_ref s ID, NIE tichá
    // filtrácia; chýbajúca tabuľka = overenie nie je možné (vzor
    // `id_set_silent` z WI 237), NIE domnienka že referencia väzí.
    let txn_accounts: Option<HashSet<i64>> = id_set_silent(conn, "ACCOUNTLIST_V1");
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        // WI 248 (karta a): prítomnosť nohy prevodu hlásená menovito
        // `transfer_legs_present` s POČTOM, nie ticho preskočená
        let mut legs_toaccountid = 0usize;
        let mut legs_toamount = 0usize;
        if let Some(rows) = rows_of(conn, "CHECKINGACCOUNT_V1", &mut p) {
            // WI 516: chýbajúci **stĺpec** je pravda o tabuľke, nie o
            // riadku — hlási sa raz, nie toľkokrát koľko je riadkov
            // (50k riadkov by do reportu vložilo 50k rovnakých položiek).
            let mut txn_id_column_reported = false;
            for row in rows {
                total += 1;
                // WI 516: ID z MENA stĺpca `TRANSID` (nie z pozície 0) a
                // chýbajúce ID je menovitá chyba, NIE tiché `continue`.
                // `source_id: 0` = ID riadka nepoznáme — práve to je
                // obsahom chyby; MMEX ID sú >= 1, takže 0 nikoho nemätie.
                let id = match txn_id_of(&row) {
                    Ok(v) => v,
                    Err(e) => {
                        if e == TxnIdError::ColumnMissing {
                            if !txn_id_column_reported {
                                p.errors.push(MapRowError {
                                    source_table: "CHECKINGACCOUNT_V1",
                                    source_id: 0,
                                    code: e.code(),
                                    detail: format!(
                                        "{} — žiadny riadok sa nemapuje; fallback na pozíciu 0 je zakázaný (WI 516)",
                                        e.reason()
                                    ),
                                });
                                txn_id_column_reported = true;
                            }
                        } else {
                            p.errors.push(MapRowError {
                                source_table: "CHECKINGACCOUNT_V1",
                                source_id: 0,
                                code: e.code(),
                                detail: format!(
                                    "riadok #{total} CHECKINGACCOUNT_V1: {} — riadok sa nemapuje (WI 516)",
                                    e.reason()
                                ),
                            });
                        }
                        errors += 1;
                        continue;
                    }
                };
                txn_ids.insert(id);
                let mut row_ok = true;
                // dátum
                if let Some(i) = col_idx(&row, "TRANSDATE") {
                    if let Some(d) = cell_text(&row, i) {
                        if !valid_mmex_date(&d) {
                            p.errors.push(MapRowError {
                                source_table: "CHECKINGACCOUNT_V1",
                                source_id: id,
                                code: "mmex_bad_date",
                                detail: format!(
                                    "TRANSDATE '{d}' nie je YYYY-MM-DD ani YYYY-MM-DDTHH:MM:SS"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                }
                // STATUS skratky
                if let Some(i) = col_idx(&row, "STATUS") {
                    let s = cell_text(&row, i).unwrap_or_default();
                    if !valid_status(&s) {
                        p.warnings.push(format!(
                            "txn_unknown_status: CHECKINGACCOUNT_V1 id={id} STATUS '{s}' nie je v \"\"/R/V/F/D (doc 1019 §3.2 ⚠)"
                        ));
                    }
                }
                // kôš (D-09): DELETEDTIME neprázdny → mapovať so značkou koša
                let in_trash = col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty());
                if in_trash {
                    trash += 1;
                }
                // -1 = nevyplnené (karta): TOACCOUNTID/PAYEEID/CATEGID
                // WI 248: `to_acc` dvíham sem — nohy prevodu potrebujú
                // cieľový účet skôr, než sa prevádza `TOTRANSAMOUNT`
                let to_acc = col_idx(&row, "TOACCOUNTID").and_then(|i| cell_i64(&row, i));
                if col_idx(&row, "TOACCOUNTID").is_some() && to_acc.is_none() {
                    p.warnings.push(format!(
                        "txn_toaccountid_missing: CHECKINGACCOUNT_V1 id={id} bez TOACCOUNTID; -1 = nevyplnené (karta)"
                    ));
                }
                // peniaze: TRANSAMOUNT v mene ZDROJOVÉHO účtu
                let acc_id = col_idx(&row, "ACCOUNTID").and_then(|i| cell_i64(&row, i));
                if let Some(a) = acc_id {
                    txn_account.insert(id, a);
                }
                let decimals = acc_id.and_then(|a| account_decimals.get(&a).copied());
                // WI 248 (karta b): zdrojová noha — minor units + mierka
                // ZDROJOVÉHO účta pre TransferLeg; nikdy f64 (D-35)
                let mut from_minor: Option<i64> = None;
                if let Some(i) = col_idx(&row, "TRANSAMOUNT") {
                    match (cell_f64(&row, i), decimals) {
                        (Some(v), Some(d)) => {
                            match to_minor_units(v, d) {
                                Some((minor, delta_e6)) => {
                                    // WI 244: suma hlavičky v i64 minor
                                    // units — základ porovnania splitov
                                    txn_transamount_minor.insert(id, minor);
                                    from_minor = Some(minor);
                                    if delta_e6 != 0 {
                                        p.roundings.push(RoundingNote {
                                            source_table: "CHECKINGACCOUNT_V1",
                                            source_id: id,
                                            column: "TRANSAMOUNT",
                                            raw: cell_text(&row, i)
                                                .unwrap_or_else(|| v.to_string()),
                                            minor_units: minor,
                                            delta_e6,
                                        });
                                    }
                                }
                                None => {
                                    p.errors.push(MapRowError {
                                        source_table: "CHECKINGACCOUNT_V1",
                                        source_id: id,
                                        code: "mmex_amount_overflow",
                                        detail: format!(
                                            "TRANSAMOUNT {v} mimo rozsahu i64 minor units"
                                        ),
                                    });
                                    row_ok = false;
                                }
                            }
                        }
                        (Some(_), None) => {
                            p.errors.push(MapRowError {
                                source_table: "CHECKINGACCOUNT_V1",
                                source_id: id,
                                code: "mmex_currency_missing",
                                detail: "zdrojový účet nemá zistenú mierku zo zdroja — tichá mierka 2 je zakázaná".to_string(),
                            });
                            row_ok = false;
                        }
                        (None, _) => {
                            p.errors.push(MapRowError {
                                source_table: "CHECKINGACCOUNT_V1",
                                source_id: id,
                                code: "mmex_amount_unreadable",
                                detail: "TRANSAMOUNT nie je čitateľná ako číslo".to_string(),
                            });
                            row_ok = false;
                        }
                    }
                }
                // WI 248 (karta a–g): nohy prevodu `TOACCOUNTID`/
                // `TOTRANSAMOUNT` (karta hovorí `TOAMOUNT`) — OBE nohy sa
                // prevádzajú na i64 minor units cez mierku PRÍSLUŠNÉ meny:
                // zdrojová noha = mena zdrojového účta, cieľová noha =
                // `TOCURRENCYID` ak existuje, inak mena cieľového účta.
                // Nikdy `f64` (D-35), nikdy tiché `2` (WI 222). Prasknutý
                // `TOACCOUNTID` = menovitý `mmex_dangling_ref` s ID (karta
                // c, nie tichá filtrácia); `-1` = nevyplnené, NIE dangling
                // (karta g); neúplná noha menovito (karta d); cieľová noha
                // bez čitateľnej mierky menovito
                // `transfer_toamount_scale_missing` (karta e, vzor
                // `account_initialbal_scale_missing` WI 247); mimo rozsahu
                // menovito `mmex_amount_overflow` (karta f).
                let to_cur_id = col_idx(&row, "TOCURRENCYID").and_then(|i| cell_i64(&row, i));
                let to_amt_idx =
                    col_idx(&row, "TOTRANSAMOUNT").or_else(|| col_idx(&row, "TOAMOUNT"));
                let to_amt_present = to_amt_idx.is_some_and(|i| cell_present(&row, i));
                let to_amt_raw = to_amt_idx.and_then(|i| cell_f64(&row, i));
                let has_target = to_acc.is_some_and(|t| t != -1);
                if has_target {
                    legs_toaccountid += 1;
                }
                if to_amt_present {
                    legs_toamount += 1;
                }
                // (c/g) prasknutý TOACCOUNTID = menovitý mmex_dangling_ref
                // s ID; -1 = nevyplnené (doc 1019 §3.2), nikdy dangling
                if let Some(t) = to_acc.filter(|t| *t != -1) {
                    if txn_accounts.as_ref().is_some_and(|s| !s.contains(&t)) {
                        p.errors.push(MapRowError {
                            source_table: "CHECKINGACCOUNT_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "TOACCOUNTID={t} nie je v ACCOUNTLIST_V1 — cieľ prevodu väzí (karta WI 248: menovito s ID, nie tichá filtrácia)"
                            ),
                        });
                        row_ok = false;
                    }
                }
                // (d) neúplná noha: TOAMOUNT bez TOACCOUNTID (alebo
                // naopak) = HLÁSENÉ menovito, nie ticho preskočené;
                // riadok sa mapuje ďalej (vzor schedule_repeats_unknown
                // WI 237 — menovitá hláška NIE je tichá filtrácia)
                if has_target != to_amt_present {
                    p.warnings.push(format!(
                        "transfer_leg_incomplete: CHECKINGACCOUNT_V1 id={id} TOACCOUNTID={} / TOTRANSAMOUNT={} — jedna noha prevodu chýba; hlásené menovito, nie ticho preskočené (karta WI 248 d; -1 = nevyplnené, doc 1019 §3.2)",
                        match to_acc {
                            None => "chýba/NULL".to_string(),
                            Some(t) => t.to_string(),
                        },
                        if to_amt_present { "prítomná" } else { "chýba/NULL" },
                    ));
                }
                // (b/e/f) cieľová noha: mierka z TOCURRENCYID ak existuje,
                // inak z meny cieľového účta — prevod na i64 minor units
                let to_decimals = to_cur_id
                    .filter(|c| *c != -1)
                    .and_then(|c| currencies.get(&c).and_then(|cur| cur.decimals))
                    .or_else(|| {
                        to_acc
                            .filter(|t| *t != -1)
                            .and_then(|t| account_decimals.get(&t).copied())
                    });
                let mut to_minor: Option<i64> = None;
                if has_target && to_amt_present {
                    match (to_amt_raw, to_decimals) {
                        (Some(v), Some(d)) => match to_minor_units(v, d) {
                            Some((minor, delta_e6)) => {
                                to_minor = Some(minor);
                                if delta_e6 != 0 {
                                    p.roundings.push(RoundingNote {
                                        source_table: "CHECKINGACCOUNT_V1",
                                        source_id: id,
                                        column: "TOTRANSAMOUNT",
                                        raw: cell_text(&row, to_amt_idx.unwrap_or(0))
                                            .unwrap_or_else(|| v.to_string()),
                                        minor_units: minor,
                                        delta_e6,
                                    });
                                }
                            }
                            None => {
                                p.errors.push(MapRowError {
                                    source_table: "CHECKINGACCOUNT_V1",
                                    source_id: id,
                                    code: "mmex_amount_overflow",
                                    detail: format!(
                                        "TOTRANSAMOUNT {v} mimo rozsahu i64 minor units pri mierke {d} desatinných miest (karta WI 248 f)"
                                    ),
                                });
                                row_ok = false;
                            }
                        },
                        (Some(_), None) => {
                            p.errors.push(MapRowError {
                                source_table: "CHECKINGACCOUNT_V1",
                                source_id: id,
                                code: "transfer_toamount_scale_missing",
                                detail: "cieľová noha prevodu nemá čitateľnú mierku v CURRENCYFORMATS_V1 (TOCURRENCYID ani mena cieľového účta) — TOTRANSAMOUNT sa NEPREVEDIE na minor units; tichá mierka 2 je zakázaná (WI 222; karta WI 248 e, vzor account_initialbal_scale_missing WI 247)".to_string(),
                            });
                            row_ok = false;
                        }
                        (None, _) => {
                            p.errors.push(MapRowError {
                                source_table: "CHECKINGACCOUNT_V1",
                                source_id: id,
                                code: "mmex_amount_unreadable",
                                detail: "TOTRANSAMOUNT nie je čitateľná ako číslo (karta WI 248; vzor mmex_amount_unreadable WI 223)".to_string(),
                            });
                            row_ok = false;
                        }
                    }
                }
                // (a) záznam nohy prevodu — náhľad exposes both legs in
                // minor units (iba SELECT, nič sa nespája ani nezapíše)
                if has_target || to_amt_present {
                    p.transfer_legs.push(TransferLeg {
                        source_table: "CHECKINGACCOUNT_V1",
                        source_id: id,
                        to_account_id: to_acc,
                        from_minor,
                        to_minor,
                        from_decimals: decimals,
                        to_decimals,
                        in_trash,
                    });
                }
                if row_ok {
                    propose(
                        "fin_transaction",
                        &mut p.map_records,
                        "CHECKINGACCOUNT_V1",
                        id,
                    );
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        // WI 248 (karta a): prítomnosť nohy prevodu hlásená menovito s
        // POČTOM — nikdy ticho preskočená (vzor split_rows_present WI 244)
        if legs_toaccountid + legs_toamount > 0 {
            p.warnings.push(format!(
                "transfer_legs_present: CHECKINGACCOUNT_V1 rows_with_toaccountid={legs_toaccountid} rows_with_totransamount={legs_toamount} — zdroj obsahuje nohy prevodu (doc 1019 §3.2; karta WI 248 a: hlásené menovito s počtom, nie ticho preskočené)"
            ));
        }
        p.counts.push(TableCount {
            source_table: "CHECKINGACCOUNT_V1",
            total,
            mapped,
            errors,
            trash,
        });
    }

    // --- 4) splity: SPLITTRANSACTIONS_V1 → fin_tx_split --------------------
    // WI 232: ID kategórií pre kontrolu CATEGID splitov (karta: chýbajúca
    // kategória = menovitý mmex_dangling_ref, nie tichá filtrácia). Varovanie
    // o chýbajúcej tabuľke pridáva sekcia 6 — tu čítame bez varovania.
    // WI 233: separátne množiny rodičov/podkategórií pre starý model
    // `CATEGID`+`SUBCATEGID` v rozpočtoch (doc 1019 §2/§3.10 ⚠)
    let cat_parent_ids: Option<HashSet<i64>> = id_set_silent(conn, "CATEGORY_V1");
    let cat_sub_ids: Option<HashSet<i64>> = id_set_silent(conn, "SUBCATEGORY_V1");
    // WI 241: tvar kategóriového modelu — JEDNO rozpoznávanie (`category_model_shape`)
    // zdieľané s rozpočtovou vetvou WI 233 aj sekciou 6. `PARENTID` zisťujem
    // z stĺpcov zdroja, NIE domnienkou; `SUBCATEGORY_V1` z jej prítomnosti.
    let category_has_parentid = table_columns(conn, "CATEGORY_V1")
        .is_some_and(|c| c.iter().any(|n| n.eq_ignore_ascii_case("PARENTID")));
    let cat_shape = category_model_shape(cat_sub_ids.is_some(), category_has_parentid);
    let category_ids: Option<HashSet<i64>> = match (cat_parent_ids.clone(), cat_sub_ids.clone()) {
        (Some(a), Some(b)) => {
            let mut m = a;
            m.extend(b);
            Some(m)
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    // WI 233: ID splitov pre kontrolu TAGLINK REFTYPE='splittransaction'
    // WI 244 (karta, doslovne): prítomnosť hlásená menovito
    // `split_rows_present` s počtom; prasknutý TRANSID menovito
    // `mmex_dangling_ref` s ID (WI 232); súčet splitov per TRANSID cez
    // i64 `checked_add` v minor units — nikdy `f64` (D-35, starý
    // `split_sum_unverified` s f64 súčtom zaniká); mierka VŽDY zo zdroja
    // (mena zdrojového účtu, `CURRENCYFORMATS_V1.SCALE`), nikdy tiché
    // `2` (WI 222); nesúčet s `TRANSAMOUNT` hlavičky menovito
    // `split_sum_mismatch` s OBOJMI sumami v minor units (doc 1019 §3.3
    // „inak varovanie“ → varovanie); pretečenie menovito
    // `split_sum_overflow` (vzory `budget_split_sum_overflow` WI 233,
    // `mmex_amount_overflow`); `-1` v `CATEGID`/`SUBCATEGID` =
    // nenastavené, NIE dangling; kôš cez `DELETEDTIME` (D-09), nikdy
    // hard delete.
    let mut split_ids: HashSet<i64> = HashSet::new();
    // WI 256: názvy kategórií pre `splits_preview` — DRUHÉ čítanie iba
    // `SELECT` (sekcia 6 číta tieto tabuľky na strom, ale názvy
    // neuchováva); chýbajúca tabuľka/stĺpec = prázdna mapa, nie domnienka.
    let cat_names: HashMap<i64, String> = name_map_silent(conn, "CATEGORY_V1", "CATEGNAME");
    let subcat_names: HashMap<i64, String> =
        name_map_silent(conn, "SUBCATEGORY_V1", "SUBCATEGNAME");
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        // WI 244: TRANSID → súčet riadkov rozdelenia v i64 minor units
        // (nikdy f64 — D-35); mierka = mena zdrojového účtu transakcie
        // WI 527: `BTreeMap`, nie `HashMap` — iterácia nižšie (súčet splitov)
        // vpisuje `split_sum_mismatch` / `split_sum_header_unreadable` warnings
        // do `p.warnings` a ich poradie musí byť deterministické.
        let mut split_sums: BTreeMap<i64, i64> = BTreeMap::new();
        let mut split_scale_warned: HashSet<i64> = HashSet::new();
        if let Some(rows) = rows_of(conn, "SPLITTRANSACTIONS_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                split_ids.insert(id);
                // WI 244 (karta f): kôš cez DELETEDTIME — doc §3.3 stĺpec
                // neuvádza → čítam schema-tolerantne, len ak v zdroji je;
                // riadok sa mapuje a počíta v `trash`, nikdy hard delete
                // (D-09)
                let in_trash = col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty());
                if in_trash {
                    trash += 1;
                }
                let trans_id = col_idx(&row, "TRANSID").and_then(|i| cell_i64(&row, i));
                if !trans_id.is_some_and(|t| txn_ids.contains(&t)) {
                    p.errors.push(MapRowError {
                        source_table: "SPLITTRANSACTIONS_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "TRANSID {trans_id:?} nie je v CHECKINGACCOUNT_V1 — split bez transakcie (karta WI 232: menovito, nie ticho)"
                        ),
                    });
                    errors += 1;
                    continue;
                }
                // sem dopadnú len riadky s existujúcim TRANSID
                let t = trans_id.unwrap_or_default();
                // WI 244 (karta c): mierka splitu = mena ZDROJOVÉHO účtu
                // transakcie (rovnaká ako pri TRANSAMOUNT); nezistená =
                // menovité varovanie, nikdy tiché `2` (WI 222)
                let decimals = txn_account
                    .get(&t)
                    .and_then(|a| account_decimals.get(a).copied());
                // WI 256: štruktúrovaný OBSAH riadku — jedna položka za
                // riadok s platným TRANSID (prasknutý TRANSID ostáva len
                // menovitá chyba, D-135); kôš je v obsahu s in_trash=true
                // (D-09) a existujúce počty/guardy sa nemenia. Kategóriu
                // reportujem tak, ako ju reportuje zdroj (CATEGORYID nový
                // model, inak CATEGID+SUBCATEGID, WI 241); amount_minor
                // doplní nižšie presne tá istá WI 244 konverzia (nikdy
                // f64, nikdy tiché `2`).
                let pv_category_id = col_idx(&row, "CATEGORYID")
                    .and_then(|i| cell_i64(&row, i))
                    .or_else(|| col_idx(&row, "CATEGID").and_then(|i| cell_i64(&row, i)));
                let pv_subcategory_id = col_idx(&row, "SUBCATEGID").and_then(|i| cell_i64(&row, i));
                let pv_pos = p.splits_preview.len();
                p.splits_preview.push(SplitPreview {
                    source_id: id,
                    trans_id: t,
                    category_id: pv_category_id,
                    subcategory_id: pv_subcategory_id,
                    category_name: resolve_split_category_name(
                        pv_category_id,
                        pv_subcategory_id,
                        &cat_names,
                        &subcat_names,
                    ),
                    amount_minor: None,
                    notes: col_idx(&row, "NOTES").and_then(|i| cell_text(&row, i)),
                    in_trash,
                });
                if let Some(i) = col_idx(&row, "SPLITTRANSAMOUNT") {
                    if let Some(v) = cell_f64(&row, i) {
                        match decimals {
                            Some(d) => match to_minor_units(v, d) {
                                Some((minor, delta_e6)) => {
                                    // WI 256: suma previewu je tá istá
                                    // i64 minor units ako súčet WI 244
                                    p.splits_preview[pv_pos].amount_minor = Some(minor);
                                    if delta_e6 != 0 {
                                        p.roundings.push(RoundingNote {
                                            source_table: "SPLITTRANSACTIONS_V1",
                                            source_id: id,
                                            column: "SPLITTRANSAMOUNT",
                                            raw: cell_text(&row, i)
                                                .unwrap_or_else(|| v.to_string()),
                                            minor_units: minor,
                                            delta_e6,
                                        });
                                    }
                                    match split_sums.get(&t).copied() {
                                        Some(cur) => match cur.checked_add(minor) {
                                            Some(s) => {
                                                split_sums.insert(t, s);
                                            }
                                            None => {
                                                p.errors.push(MapRowError {
                                                    source_table: "SPLITTRANSACTIONS_V1",
                                                    source_id: id,
                                                    code: "split_sum_overflow",
                                                    detail: format!(
                                                        "súčet splitov TRANSID={t} prerieši i64 minor units — sčítavam {cur} + {minor} (i64 checked_add, nikdy f64; vzor budget_split_sum_overflow WI 233; karta WI 244)"
                                                    ),
                                                });
                                                errors += 1;
                                                continue;
                                            }
                                        },
                                        None => {
                                            split_sums.insert(t, minor);
                                        }
                                    }
                                }
                                None => {
                                    p.errors.push(MapRowError {
                                        source_table: "SPLITTRANSACTIONS_V1",
                                        source_id: id,
                                        code: "mmex_amount_overflow",
                                        detail: format!(
                                            "SPLITTRANSAMOUNT {v} mimo rozsahu i64 minor units"
                                        ),
                                    });
                                    errors += 1;
                                    continue;
                                }
                            },
                            None => {
                                if split_scale_warned.insert(t) {
                                    p.warnings.push(format!(
                                        "split_scale_unknown: SPLITTRANSACTIONS_V1 TRANSID={t} — zdrojový účet transakcie nemá zistenú mierku zo zdroja (CURRENCYFORMATS_V1.SCALE); súčet splitov sa v náhľade neprevedie do minor units; tichá mierka 2 je zakázaná (WI 222; D-35)"
                                    ));
                                }
                            }
                        }
                    }
                }
                // WI 232: CATEGID splitu — -1 = nevyplnené (doc 1019 §3),
                // inak MUSÍ existovať v CATEGORY_V1 (+ SUBCATEGORY_V1 staré)
                if let (Some(set), Some(i)) = (&category_ids, col_idx(&row, "CATEGID")) {
                    if let Some(c) = cell_i64(&row, i) {
                        if c != -1 && !set.contains(&c) {
                            p.errors.push(MapRowError {
                                source_table: "SPLITTRANSACTIONS_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "CATEGID={c} nie je v CATEGORY_V1/SUBCATEGORY_V1 — chýbajúca kategória (karta WI 232)"
                                ),
                            });
                            errors += 1;
                            continue;
                        }
                    }
                }
                // WI 244 (karta e): starý model CATEGID+SUBCATEGID —
                // `-1` = NENASTAVENÉ (doc 1019 §3), NIE dangling;
                // prasknutý SUBCATEGID = menovitý mmex_dangling_ref;
                // stĺpec SUBCATEGID bez SUBCATEGORY_V1 = menovité
                // varovanie (vzor budget_category_model_ambiguous WI 233,
                // rozpoznávanie zdieľaným kódom category_model_shape WI 241)
                if let Some(si) = col_idx(&row, "SUBCATEGID") {
                    if let Some(s) = cell_i64(&row, si) {
                        if s != -1 {
                            match &cat_sub_ids {
                                Some(set) if !set.contains(&s) => {
                                    p.errors.push(MapRowError {
                                        source_table: "SPLITTRANSACTIONS_V1",
                                        source_id: id,
                                        code: "mmex_dangling_ref",
                                        detail: format!(
                                            "SUBCATEGID={s} nie je v SUBCATEGORY_V1 — split s prasknutou podkategóriou (starý model CATEGID+SUBCATEGID, doc 1019 §2; karta WI 244)"
                                        ),
                                    });
                                    errors += 1;
                                    continue;
                                }
                                None => {
                                    p.warnings.push(format!(
                                        "split_category_model_ambiguous: SPLITTRANSACTIONS_V1 id={id} má SUBCATEGID={s}, ale SUBCATEGORY_V1 v zdroji nie je (tvar kategóriového modelu zdroja: {} — rozpoznané zdieľaným kódom category_model_shape, WI 241/WI 233) — neznáma kombinácia, mapujem s varovaním (karta WI 244)",
                                        cat_shape.label()
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                propose(
                    "fin_tx_split",
                    &mut p.map_records,
                    "SPLITTRANSACTIONS_V1",
                    id,
                );
                mapped += 1;
            }
        }
        // WI 244 (karta a): prítomnosť SPLITTRANSACTIONS_V1 je HLÁSENÁ
        // menovito s počtom riadkov — nikdy ticho preskočená
        if total > 0 {
            p.warnings.push(format!(
                "split_rows_present: SPLITTRANSACTIONS_V1 rows={total} — zdroj obsahuje riadky rozdelenia (doc 1019 §3.3; karta WI 244: hlásené, nie ticho preskočené)"
            ));
        }
        // WI 244 (karta c): súčet splitov per TRANSID vs. TRANSAMOUNT
        // hlavičky — OBOJE v i64 minor units; nesúčet hlásený menovito
        // `split_sum_mismatch` s oboma sumami (doc 1019 §3.3 „inak
        // varovanie“); nečitateľná hlavička = menovité
        // `split_sum_header_unreadable`, NIE ticho
        for (t, sum) in &split_sums {
            match txn_transamount_minor.get(t) {
                Some(hdr) if hdr != sum => {
                    p.warnings.push(format!(
                        "split_sum_mismatch: SPLITTRANSACTIONS_V1 TRANSID={t} súčet riadkov = {sum} minor units ≠ TRANSAMOUNT hlavičky CHECKINGACCOUNT_V1 id={t} = {hdr} minor units (mierka zo zdroja CURRENCYFORMATS_V1.SCALE; doc 1019 §3.3; karta WI 244: menovito s oboma sumami, nikdy tiché f64 — D-35)"
                    ));
                }
                Some(_) => {}
                None => {
                    p.warnings.push(format!(
                        "split_sum_header_unreadable: SPLITTRANSACTIONS_V1 TRANSID={t} súčet riadkov = {sum} minor units, ale TRANSAMOUNT hlavičky nie je v i64 minor units (riadok hlásí vlastnú menovitú chybu) — zhoda nie je preukázateľná (karta WI 244)"
                    ));
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "SPLITTRANSACTIONS_V1",
            total,
            mapped,
            errors,
            trash,
        });
    }

    // --- 5) príjemcovia: PAYEE_V1 → fin_payee (+ PATTERN → fin_payee_pattern)
    // WI 232: payee_ids pre CUSTOMFIELDDATA REFTYPE='Payee'.
    // WI 243 (karta, doslovne): (a) ak stĺpec `PARENTID` existuje, čítam ho
    // a mapujem strom PLOCHO (`id → parent_id` v Ruste, koreň `-1`), bez
    // `WITH RECURSIVE` a bez `OFFSET` (blokátor); (b) prasknutý rodič =
    // menovitý `mmex_dangling_ref` s ID, NIE tichá filtrácia; (c) stĺpec
    // CHÝBA (staršie MMEX) → menovito `payee_hierarchy_absent`, NIE tichá
    // domnienka; (d) CYKLUS → menovito `payee_parent_cycle`, náhľad
    // nesmie spadnúť ani bežať donekonečna; (e) `HISTORYNUM`/`HISTORYDATE`
    // a online polia (`CUSTONLINECATID`/`CUSTONLINENAME`) hlásim menovito
    // `payee_online_fields_not_imported` a NIKDY neimportujem — zisťujem
    // iba prítomnosť stĺpcov, hodnoty sa nikdy nečítajú.
    let mut payee_ids: HashSet<i64> = HashSet::new();
    // WI 243: prítomnosť stĺpcov zisťujem zo schémy zdroja (`table_columns`
    // = `LIMIT 0`, číta iba hlavičku výsledku, žiadne bunky), NIE z verzie
    // a NIE domnienkou — rovnaká konvencia ako `CATEGORY_V1.PARENTID` (WI 241).
    let payee_cols = table_columns(conn, "PAYEE_V1");
    let payee_has_parentid = payee_cols
        .as_ref()
        .is_some_and(|c| c.iter().any(|n| n.eq_ignore_ascii_case("PARENTID")));
    // WI 243 (e): menovité online/mincovné stĺpce — IBA názvy prítomné
    // v zdroji; hodnoty sa nikdy nečítajú ani neimportujú.
    let payee_online_cols: Vec<String> = payee_cols
        .as_ref()
        .map(|c| {
            c.iter()
                .filter(|n| {
                    [
                        "HISTORYNUM",
                        "HISTORYDATE",
                        "CUSTONLINECATID",
                        "CUSTONLINENAME",
                    ]
                    .into_iter()
                    .any(|w| n.eq_ignore_ascii_case(w))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    // množina ID celého `PAYEE_V1` pred cyklom (kontrola dangling rodičov;
    // rovnaká konvencia ako `cat_parent_ids` vo WI 241 — varovanie
    // `table_missing` hlásí nižšie `rows_of`)
    let payee_id_set: Option<HashSet<i64>> = id_set_silent(conn, "PAYEE_V1");
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut payee_present = false;
        // PLOCHÉ hrany: uzol → rodič; koreň má `parent_id = -1` (karta
        // doslovne) a v `parent_of` je mapovaný na `None`; prasknutý rodič
        // zostáva ako kľúč mimo `node_set` (walk ho rozpozná, chyba už
        // hlásená pri čítaní)
        let mut parent_of: HashMap<i64, Option<i64>> = HashMap::new();
        let mut nodes: Vec<PayeeNode> = Vec::new();
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut payee_id_col = false;
        if let Some(rows) = rows_of(conn, "PAYEE_V1", &mut p) {
            payee_present = true;
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "PAYEE_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "PAYEE_V1", e, &mut payee_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                payee_ids.insert(id);
                if let Some(i) = col_idx(&row, "PATTERN") {
                    if cell_text(&row, i).is_some_and(|s| !s.trim().is_empty()) {
                        p.warnings.push(format!(
                            "payee_pattern_not_compiled: PAYEE_V1 id={id} má PATTERN — regex z cudzieho súboru sa nespúšťa/nekompiluje (karta WI 223)"
                        ));
                    }
                }
                // WI 243 (a): `PARENTID` čítam len ak stĺpec v zdroji je
                // (schema-tolerantné, staršie MMEX ho nemá → (c))
                let parent = col_idx(&row, "PARENTID").and_then(|i| cell_i64(&row, i));
                let parent_id = match parent {
                    Some(pv) if pv != -1 => {
                        if payee_id_set.as_ref().is_some_and(|s| s.contains(&pv)) {
                            Some(pv)
                        } else {
                            // (b) prasknutý rodič = menovitý `mmex_dangling_ref`
                            // s ID; uzol ZOSTÁVA v strome s hĺbkou None
                            errors += 1;
                            p.errors.push(MapRowError {
                                source_table: "PAYEE_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "PARENTID={pv} nie je v PAYEE_V1 — príjemca id={id} väzí na neexistujúcom rodičovi (karta WI 243); uzol zostáva v strome s hĺbkou None, NIE je ticho filtrovaný"
                                ),
                            });
                            Some(pv)
                        }
                    }
                    // `-1` = koreň stromu (karta WI 243 doslovne); NULL =
                    // nevyplnené → koreň; bez stĺpca = staršie MMEX →
                    // plochá zbierka WI 223, všetci korene (prítomnosť
                    // stĺpca hlásim menovito pod cyklom, NIE domnienkou)
                    _ => Some(-1),
                };
                nodes.push(PayeeNode {
                    source_id: id,
                    parent_id,
                    depth: None,
                });
                parent_of.insert(id, parent.filter(|pv| *pv != -1));
                propose("fin_payee", &mut p.map_records, "PAYEE_V1", id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "PAYEE_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
        // (c) prítomnosť `PARENTID` je HLÁSENÁ, NIE ticho sploštená:
        // stĺpec existuje → `parentid`; chýba → staršie MMEX, menovité
        // varovanie `payee_hierarchy_absent` (plochá zbierka WI 223
        // zostáva, ale NIE je to tichá domnienka)
        p.payee_hierarchy = if payee_has_parentid {
            "parentid"
        } else {
            "absent"
        };
        if payee_present && !payee_has_parentid {
            p.warnings.push(format!(
                "payee_hierarchy_absent: PAYEE_V1 neobsahuje stĺpec PARENTID — staršie MMEX bez stromu príjemcov (karta WI 243: MMEX 1.9.0+ má PARENTID s koreňom -1); {total} príjemcov mapujem PLOCHO ako korene (WI 223), chýbanie stĺpca je HLÁSENÉ menovito, NIE tichá domnienka"
            ));
        }
        // (e) online/mincovné polia hlásené menovito — IBA prítomnosť
        // stĺpcov; hodnoty sa nikdy nečítajú a NIKDY neimportujú
        if !payee_online_cols.is_empty() {
            p.warnings.push(format!(
                "payee_online_fields_not_imported: PAYEE_V1 obsahuje stĺpce {} — mincovné/online-banking polia (CUSTONLINECATID/CUSTONLINENAME = online banking, NIKDY neimportujeme; HISTORYNUM/HISTORYDATE ⚠ nie v každej verzii); hlásim IBA prítomnosť stĺpcov, hodnoty sa nikdy nečítajú (karta WI 243)",
                payee_online_cols.join(", ")
            ));
        }
        // (d) CYKLUS v `PARENTID` reťazci MUSÍ byť menovitý
        // `payee_parent_cycle` a náhľad nesmie spadnúť ani bežať
        // donekonečna: PLOCHÝ iteratívny walk s memoizáciou
        // (`flat_tree_depths`, zdieľaný kód s WI 241) vždy končí;
        // uzly cyklu ostávajú v strome s hĺbkou None.
        let node_set: HashSet<i64> = nodes.iter().map(|n| n.source_id).collect();
        let (depth_memo, cycle_nodes) = flat_tree_depths(&node_set, &parent_of, &HashSet::new());
        for ck in cycle_nodes {
            p.errors.push(MapRowError {
                source_table: "PAYEE_V1",
                source_id: ck,
                code: "payee_parent_cycle",
                detail: format!(
                    "reťazec PARENTID príjemcu id={ck} obsahuje cyklus (cudzí súbor) — hĺbka nie je definovaná, uzol zostáva v strome, NIE je ticho filtrovaný (karta WI 243)"
                ),
            });
        }
        for n in nodes.iter_mut() {
            n.depth = depth_memo.get(&n.source_id).copied().flatten();
        }
        p.payee_tree = nodes;
    }

    // --- 6) kategórie: CATEGORY_V1 (+ SUBCATEGORY_V1 staré) → fin_category --
    // WI 223: počty + mapovacie záznamy. WI 241 (karta, doslovne):
    // (a) prítomnosť `SUBCATEGORY_V1` je hlásená menovito
    //     `category_model_legacy_subcategory_v1` s POČTOM riadkov,
    // (b) legacy model sa zlučuje do JEDNÉHO stromu: `SUBCATEGORY_V1.CATEGID`
    //     ukazuje na rodiča v `CATEGORY_V1`; prasknutý rodič = menovitý
    //     `mmex_dangling_ref`, NIE tichá filtrácia (uzol zostáva, hĺbka None),
    // (c) OBOJE (`SUBCATEGORY_V1` aj `PARENTID`) = menovitý konflikt
    //     `category_model_ambiguous` (rozpoznávanie zdieľané s WI 233),
    //     model sa NIKDY nevyberá ticho — mapujú sa obe tabuľky,
    // (d) kôš cez `DELETEDTIME` (schema-tolerantne, doc §3.5 ho neuvádza),
    //     nikdy hard delete (D-09).
    // Strom sa počíta PLOCHO — mapovanie `id → parent_id` v Ruste
    // (iteratívne, memoizované), bez rekurzívneho CTE a bez `OFFSET`
    // (blokátor karty).
    {
        const CAT: &str = "CATEGORY_V1";
        const SUB: &str = "SUBCATEGORY_V1";
        type CKey = (&'static str, i64);
        let mut nodes: Vec<CategoryNode> = Vec::new();
        // ploché hrany: uzol → rodič (None = koreň, `parent_id = -1`,
        // doc 1019 §3); prasknutý rodič zostáva ako kľúč mimo `nodes`
        let mut parent_of: HashMap<CKey, Option<CKey>> = HashMap::new();
        // uzly s NEČÍDATEĽNÝM rodičom (`SUBCATEGORY_V1` bez `CATEGID`/s -1):
        // NIE sú korene — koreň je len `CATEGORY_V1`. Bez tohto rozlíšenia
        // by walk dal takému uzlu hĺbku 0 a karta by bola porušená.
        let mut broken_parent: HashSet<CKey> = HashSet::new();

        // CATEGORY_V1: nový model má stĺpec PARENTID, starý nie — bez
        // stĺpca sú všetky riadky korene (hlásené v (a)/(c) podľa tvaru)
        let mut cat_total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut cat_id_col = false;
        if let Some(rows) = rows_of(conn, CAT, &mut p) {
            for row in rows {
                cat_total += 1;
                let id = match row_id_of(&row, CAT) {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, CAT, e, &mut cat_id_col, cat_total);
                        errors += 1;
                        continue;
                    }
                };
                let in_trash = col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty());
                if in_trash {
                    trash += 1;
                }
                let parent = col_idx(&row, "PARENTID").and_then(|i| cell_i64(&row, i));
                let parent_id = match parent {
                    Some(pv) if pv != -1 => {
                        if cat_parent_ids.as_ref().is_some_and(|s| s.contains(&pv)) {
                            Some(pv)
                        } else {
                            errors += 1;
                            p.errors.push(MapRowError {
                                source_table: CAT,
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "PARENTID={pv} nie je v CATEGORY_V1 — kategória väzí na neexistujúcom rodičovi (karta WI 241); uzol zostáva v strome s hĺbkou None, NIE je ticho filtrovaný"
                                ),
                            });
                            Some(pv)
                        }
                    }
                    // -1 = koreň stromu (doc 1019 §3); bez stĺpca = starý
                    // model → všetky riadky korene; NULL = nevyplnené →
                    // koreň (tvar modelu hlásim menovito nižšie)
                    _ => Some(-1),
                };
                nodes.push(CategoryNode {
                    source_table: CAT,
                    source_id: id,
                    parent_id,
                    // koreň (`-1`) nemá rodičovskú tabuľku — len skutočný
                    // rodič z CATEGORY_V1
                    parent_table: parent_id.filter(|pv| *pv != -1).map(|_| CAT),
                    depth: None,
                    in_trash,
                });
                parent_of.insert((CAT, id), parent.filter(|pv| *pv != -1).map(|pv| (CAT, pv)));
                propose("fin_category", &mut p.map_records, CAT, id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: CAT,
            total: cat_total,
            mapped,
            errors,
            trash,
        });

        // SUBCATEGORY_V1 (legacy 1.4–1.7): rodič = CATEGID → CATEGORY_V1
        let mut sub_total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        let mut sub_present = false;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut sub_id_col = false;
        if let Some(rows) = rows_of(conn, SUB, &mut p) {
            sub_present = true;
            for row in rows {
                sub_total += 1;
                let id = match row_id_of(&row, SUB) {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, SUB, e, &mut sub_id_col, sub_total);
                        errors += 1;
                        continue;
                    }
                };
                let in_trash = col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty());
                if in_trash {
                    trash += 1;
                }
                let cat = col_idx(&row, "CATEGID").and_then(|i| cell_i64(&row, i));
                let parent_id = match cat {
                    Some(c) if c != -1 => {
                        if cat_parent_ids.as_ref().is_some_and(|s| s.contains(&c)) {
                            Some(c)
                        } else {
                            errors += 1;
                            p.errors.push(MapRowError {
                                source_table: SUB,
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "CATEGID={c} nie je v CATEGORY_V1 — podkategória legacy modelu (SUBCATEGORY_V1) väzí na neexistujúcom rodičovi (karta WI 241); uzol zostáva v strome s hĺbkou None, NIE je ticho filtrovaný"
                                ),
                            });
                            Some(c)
                        }
                    }
                    _ => {
                        // `-1`/NULL/bez stĺpca: v SUBCATEGORY_V1 to NIE je
                        // koreň (koreň je len CATEGORY_V1, doc §3: -1 =
                        // nevyplnené) → prasknutá väzba menovito, nie ticho
                        errors += 1;
                        broken_parent.insert((SUB, id));
                        p.errors.push(MapRowError {
                            source_table: SUB,
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "SUBCATEGORY_V1 id={id} nemá čitateľné CATEGID ({cat:?}) — podkategória bez rodiča; koreňom stromu je len CATEGORY_V1, -1 = nevyplnené (doc 1019 §3, karta WI 241)"
                            ),
                        });
                        None
                    }
                };
                nodes.push(CategoryNode {
                    source_table: SUB,
                    source_id: id,
                    parent_id,
                    parent_table: parent_id.map(|_| CAT),
                    depth: None,
                    in_trash,
                });
                parent_of.insert((SUB, id), parent_id.map(|c| (CAT, c)));
                propose("fin_category", &mut p.map_records, SUB, id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: SUB,
            total: sub_total,
            mapped,
            errors,
            trash,
        });

        // (a) prítomnosť SUBCATEGORY_V1 = legacy model — HLÁSENÉ menovito
        // a s POČTOM riadkov, nikdy ticho preskočená (karta WI 241)
        if sub_present {
            p.warnings.push(format!(
                "category_model_legacy_subcategory_v1: SUBCATEGORY_V1 prítomná v zdroji — legacy model kategórií starých MMEX 1.4–1.7 (doc 1019 §2; ⚠ „od ktorej verzie“ NEoverené, WI 216: 8 slotov MMEX fixtúr prázdnych); {sub_total} riadkov podkategórií zlučujem do JEDNÉHO stromu pod rodičov CATEGORY_V1 (SUBCATEGORY_V1.CATEGID → CATEGORY_V1.CATEGID), kôš cez DELETEDTIME, nikdy hard delete (D-36)"
            ));
        }
        // (c) konflikt modelov: OBOJE naraz — menovito, nikdy tichý výber
        p.category_model = cat_shape.label();
        if cat_shape == CategoryModelShape::Ambiguous {
            p.warnings.push(format!(
                "category_model_ambiguous: zdroj obsahuje OBOJE — SUBCATEGORY_V1 aj CATEGORY_V1.PARENTID — konflikt kategóriového modelu (doc 1019 §2/§3.5); model NEVYBERÁM ticho: mapujem obe tabuľky ({cat_total} + {sub_total} riadkov) a strom je ich zjednotenie s týmto menovitým varovaním (rozpoznávanie zdieľané s rozpočtovou vetvou WI 233, karta WI 241)"
            ));
        }

        // uzly stromu kategórií (CATEGORY_V1 + SUBCATEGORY_V1) pre zdieľaný
        // prechod; kľúč je (zdrojová tabuľka, id), lebo obe tabuľky zdieľajú id
        let node_set: HashSet<CKey> = nodes
            .iter()
            .map(|n| (n.source_table, n.source_id))
            .collect();
        // WI 243: prechádzka je ZDIEĽANÝ kód `flat_tree_depths` (sekcia 5
        // príjemcov ju používa tiež) — nekopíruje sa; menovitú chybu cyklu
        // hlásime tu vlastným kódom `mmex_category_cycle` (D-64).
        let (depth_memo, cycle_nodes) = flat_tree_depths(&node_set, &parent_of, &broken_parent);
        for ck in cycle_nodes {
            p.errors.push(MapRowError {
                source_table: ck.0,
                source_id: ck.1,
                code: "mmex_category_cycle",
                detail: format!(
                    "reťazec PARENTID kategórie {0} id={1} obsahuje cyklus (cudzí súbor) — hĺbka nie je definovaná, uzol zostáva v strome, NIE je ticho filtrovaný (karta WI 241)",
                    ck.0, ck.1
                ),
            });
        }
        for n in nodes.iter_mut() {
            n.depth = depth_memo
                .get(&(n.source_table, n.source_id))
                .copied()
                .flatten();
        }
        p.category_tree = nodes;
    }

    // --- 7) tagy: TAG_V1 → fin_tag, TAGLINK_V1 → fin_tx_tag -----------------
    // WI 233: TAGLINK viaže tag cez REFTYPE+REFID (doc 1019 §3.6). Presné
    // reťazce REFTYPE sú „⚠ overiť“ a bez MMEX fixtúry (WI 216) nie sú
    // overené — kandidátsku množinu menujem podľa zdrojových tabuliek a
    // neznámy REFTYPE hlásim menovitým `taglink_unknown_reftype`, NIE
    // tichou filtráciou (riadok sa mapuje ďalej). Prasknutý REFID/TAGID =
    // menovitý `mmex_dangling_ref` (karta WI 233).
    {
        // ID referenčných tabuliek ticho — varovanie o chýbajúcej tabuľke
        // patrí sekciám 3/4/8, nie sem (rovnaká konvencia ako WI 232)
        let bd_ids_silent = id_set_silent(conn, "BILLSDEPOSITS_V1");
        let bsplit_ids_silent = id_set_silent(conn, "BUDGETSPLITTRANSACTIONS_V1");
        let mut tag_ids: HashSet<i64> = HashSet::new();
        let mut total = 0usize;
        let mut mapped = 0usize;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut tag_id_col = false;
        let mut errors = 0usize;
        if let Some(rows) = rows_of(conn, "TAG_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "TAG_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "TAG_V1", e, &mut tag_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                tag_ids.insert(id);
                propose("fin_tag", &mut p.map_records, "TAG_V1", id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "TAG_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut taglink_id_col = false;
        if let Some(rows) = rows_of(conn, "TAGLINK_V1", &mut p) {
            if !rows.is_empty() {
                p.warnings.push(
                    "taglink_reftype_unverified: reťazce REFTYPE v TAGLINK_V1 sú doc 1019 §3.6 „⚠ overiť“ — kandidátske mená (transaction/splittransaction/repeating transaction/budgetsplittransaction a tabuľkové varianty) NIE sú overené bez MMEX fixtúry (WI 216: 8 slotov prázdnych)".to_string(),
                );
            }
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "TAGLINK_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "TAGLINK_V1", e, &mut taglink_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                let reftype = col_idx(&row, "REFTYPE")
                    .and_then(|i| cell_text(&row, i))
                    .unwrap_or_default();
                let refid = col_idx(&row, "REFID").and_then(|i| cell_i64(&row, i));
                // kandidátske REFTYPE → zdrojová tabuľka, na ktorú väzba
                // ukazuje (doc §3.6: transakcia, riadok rozdelenia,
                // plánovaná transakcia, riadok plánovanej)
                let target: Option<&'static str> =
                    match reftype.to_ascii_lowercase().replace('_', " ").as_str() {
                        "transaction" | "checking account" | "checkingaccount" => {
                            Some("CHECKINGACCOUNT_V1")
                        }
                        "split transaction" | "splittransaction" | "split" => {
                            Some("SPLITTRANSACTIONS_V1")
                        }
                        "repeating transaction" | "billsdeposits" | "billsdeposit" | "schedule" => {
                            Some("BILLSDEPOSITS_V1")
                        }
                        "budget split transaction"
                        | "budgetsplittransaction"
                        | "schedule split" => Some("BUDGETSPLITTRANSACTIONS_V1"),
                        _ => None,
                    };
                let mut row_ok = true;
                match target {
                    None => {
                        // NIE tichá filtrácia: riadok sa mapuje, len REFID
                        // nedokážem overiť (cieľovú tabuľku nepoznáme)
                        p.warnings.push(format!(
                            "taglink_unknown_reftype: TAGLINK_V1 id={id} REFTYPE '{reftype}' mimo kandidátskej množiny (doc 1019 §3.6 ⚠) — REFID sa nedá skontrolovať, riadok sa mapuje, NIE je ticho filtrovaný"
                        ));
                    }
                    Some(tbl) => {
                        let known: Option<&HashSet<i64>> = match tbl {
                            "CHECKINGACCOUNT_V1" => Some(&txn_ids),
                            "SPLITTRANSACTIONS_V1" => Some(&split_ids),
                            "BILLSDEPOSITS_V1" => bd_ids_silent.as_ref(),
                            _ => bsplit_ids_silent.as_ref(),
                        };
                        // -1 = nevyplnené (doc 1019 §3) → prasknutá väzba
                        let ok = match (refid, known) {
                            (Some(r), Some(set)) => r != -1 && set.contains(&r),
                            (Some(r), None) => r != -1, // tabuľka chýba — overenie nie je možné
                            (None, _) => false,
                        };
                        if !ok {
                            p.errors.push(MapRowError {
                                source_table: "TAGLINK_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "REFID={refid:?} (REFTYPE '{reftype}') nie je v {tbl} — tag väzí na neexistujúcom zázname (karta WI 233: menovito, nie ticho)"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                }
                // TAGID musí existovať v TAG_V1; -1 = nevyplnené (§3)
                let tag_id = col_idx(&row, "TAGID").and_then(|i| cell_i64(&row, i));
                let tag_ok = matches!(tag_id, Some(t) if t != -1 && tag_ids.contains(&t));
                if !tag_ok {
                    p.errors.push(MapRowError {
                        source_table: "TAGLINK_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "TAGID={tag_id:?} nie je v TAG_V1 (-1 = nevyplnené, doc 1019 §3) — väzba tagu bez tagu (karta WI 233)"
                        ),
                    });
                    row_ok = false;
                }
                if row_ok {
                    propose("fin_tx_tag", &mut p.map_records, "TAGLINK_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "TAGLINK_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
    }

    // --- 8) plány: BILLSDEPOSITS_V1 → fin_schedule,
    //        BUDGETSPLITTRANSACTIONS_V1 → fin_schedule_split -----------------
    // WI 232: bd_ids pre CUSTOMFIELDDATA REFTYPE='Repeating Transaction'
    let mut bd_ids: HashSet<i64> = HashSet::new();
    // WI 233: varovanie o nedostupnej mierke rozpočtov povie raz, nie per riadok
    let mut budget_scale_warned = false;
    {
        // WI 237: referenčné množiny s Option semantikou — chýbajúca
        // tabuľka = overenie nie je možné (varovanie o nej pália sekcie
        // 1/4/6), NIE tichá domnienka, že referencia väzí.
        let bd_accounts: Option<HashSet<i64>> = id_set_silent(conn, "ACCOUNTLIST_V1");
        let bd_payees: Option<HashSet<i64>> = id_set_silent(conn, "PAYEE_V1");
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        let mut repeats_named: HashMap<String, usize> = HashMap::new();
        let mut repeats_col_missing_warned = false;
        // WI 248 (karta a): prítomnosť nohy prevodu hlásená menovito
        // `transfer_legs_present` s POČTOM, nie ticho preskočená
        let mut legs_toaccountid = 0usize;
        let mut legs_toamount = 0usize;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut bd_id_col = false;
        if let Some(rows) = rows_of(conn, "BILLSDEPOSITS_V1", &mut p) {
            if !rows.is_empty() {
                // WI 237 (karta): kódy 0–16 sú doc §3.9 „⚠ overiť každý
                // kód“ a bez MMEX fixtúry (WI 216) overené nie sú —
                // menovité mapovanie je predpoklad z docu, hlásený raz.
                p.warnings.push(
                    "schedule_repeats_unverified: kódy REPEATS 0–16 sú v doc 1019 §3.9 „⚠ overiť každý kód“ — bez MMEX fixtúry (WI 216: 8 slotov manifestu prázdnych) NIE sú overené; menovité mapovanie je predpoklad z docu, nie overená pravda".to_string(),
                );
            }
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "BILLSDEPOSITS_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "BILLSDEPOSITS_V1", e, &mut bd_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                bd_ids.insert(id);
                let mut row_ok = true;
                // (a) REPEATS: neznámy/nezmapovaný MUSÍ byť menovitý
                // `schedule_repeats_unknown`, NIE tichá domnienka a NIE
                // tichá filtrácia — riadok sa mapuje ďalej (karta WI 237).
                match col_idx(&row, "REPEATS") {
                    None => {
                        if !repeats_col_missing_warned {
                            repeats_col_missing_warned = true;
                            p.warnings.push(
                                "schedule_repeats_unknown: BILLSDEPOSITS_V1 nemá stĺpec REPEATS — opakovanie neviem čítať, nemapujem ho na žiadny kód (karta WI 237: nie tichá domnienka)".to_string(),
                            );
                        }
                        *repeats_named
                            .entry("missing_column".to_string())
                            .or_default() += 1;
                    }
                    Some(i) => match cell_i64(&row, i) {
                        None => {
                            p.warnings.push(format!(
                                "schedule_repeats_unknown: BILLSDEPOSITS_V1 id={id} REPEATS=NULL/nečitateľné — neznáme opakovanie HLÁSENÉ menovito, riadok sa mapuje, NIE je ticho preskočený (karta WI 237)"
                            ));
                            *repeats_named.entry("unknown:null".to_string()).or_default() += 1;
                        }
                        Some(r) => {
                            let base = r.rem_euclid(100);
                            let mode = r.div_euclid(100);
                            match (schedule_repeat_name(base), schedule_exec_mode_name(mode)) {
                                (Some(name), Some(exec)) => {
                                    *repeats_named.entry(name.to_string()).or_default() += 1;
                                    if mode > 0 {
                                        // (b) +100/+200 = režim automatického
                                        // vykonania (s potvrdením / potichu),
                                        // doc §3.9 „⚠ overiť“ a bez fixtúry →
                                        // samostatné menovité varovanie, NIE
                                        // „predvolene manual“ (karta WI 237).
                                        p.warnings.push(format!(
                                            "schedule_exec_mode_unverified: BILLSDEPOSITS_V1 id={id} REPEATS={r} = režim +{} ({exec}) — doc 1019 §3.9 „⚠ overiť“, bez MMEX fixtúry (WI 216) NEOVERENÝ; nedávam žiadny predvolený režim (karta WI 237)",
                                            mode * 100
                                        ));
                                        *repeats_named.entry(exec.to_string()).or_default() += 1;
                                    }
                                }
                                _ => {
                                    p.warnings.push(format!(
                                        "schedule_repeats_unknown: BILLSDEPOSITS_V1 id={id} REPEATS={r} mimo doc 1019 §3.9 (základ 0–16, režim +100/+200) — nezmapované opakovanie HLÁSENÉ menovito, riadok sa mapuje, NIE je ticho preskočený (karta WI 237)"
                                    ));
                                    *repeats_named.entry(format!("unknown:{r}")).or_default() += 1;
                                }
                            }
                        }
                    },
                }
                // (d) STATUS (rovnaké pole ako §3.2: skratky `""`/R/V/F/D ⚠):
                // neznáma skratka = menovité varovanie, nie tichý prepis.
                if let Some(i) = col_idx(&row, "STATUS") {
                    let s = cell_text(&row, i).unwrap_or_default();
                    if !valid_status(&s) {
                        p.warnings.push(format!(
                            "schedule_status_unknown: BILLSDEPOSITS_V1 id={id} STATUS '{s}' nie je v \"\"/R/V/F/D (doc 1019 §3.2/§3.9 ⚠) — neinterpretujem ju"
                        ));
                    }
                }
                // (e) kôš (D-09): DELETEDTIME neprázdny → mapovať so značkou
                // koša, nikdy hard delete. Doc §3.9 stĺpec neuvádza →
                // schema-tolerantne, len ak v zdroji skutočne je.
                let in_trash = col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty());
                if in_trash {
                    trash += 1;
                }
                // (c) prasknuté ACCOUNTID/TOACCOUNTID/PAYEEID/CATEGID =
                // menovitý mmex_dangling_ref (D-64); -1 = nevyplnené
                // (doc 1019 §3) ošetrované sentinelne, NIE ako id.
                let acc_id = col_idx(&row, "ACCOUNTID").and_then(|i| cell_i64(&row, i));
                match acc_id {
                    // None = stĺpec/NULL — nemám čo kontrolovať
                    Some(-1) => {
                        p.errors.push(MapRowError {
                            source_table: "BILLSDEPOSITS_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: "ACCOUNTID=-1 = nevyplnené (doc 1019 §3) — plán bez účtu; -1 ošetrované sentinelne, nie ako id (karta WI 237)".to_string(),
                        });
                        row_ok = false;
                    }
                    Some(a) if bd_accounts.as_ref().is_some_and(|s| !s.contains(&a)) => {
                        p.errors.push(MapRowError {
                            source_table: "BILLSDEPOSITS_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "ACCOUNTID={a} nie je v ACCOUNTLIST_V1 — plán väzí na neexistujúcom účte (karta WI 237: menovito, nie ticho)"
                            ),
                        });
                        row_ok = false;
                    }
                    _ => {}
                }
                let to_acc = col_idx(&row, "TOACCOUNTID").and_then(|i| cell_i64(&row, i));
                if let Some(t) = to_acc.filter(|t| *t != -1) {
                    // -1 = nevyplnené (nie prevod), nie id (doc §3.2/§3.9)
                    if bd_accounts.as_ref().is_some_and(|s| !s.contains(&t)) {
                        p.errors.push(MapRowError {
                            source_table: "BILLSDEPOSITS_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "TOACCOUNTID={t} nie je v ACCOUNTLIST_V1 — cieľ prevodu väzí (karta WI 237)"
                            ),
                        });
                        row_ok = false;
                    }
                }
                let payee = col_idx(&row, "PAYEEID").and_then(|i| cell_i64(&row, i));
                if let Some(pe) = payee.filter(|pe| *pe != -1) {
                    if bd_payees.as_ref().is_some_and(|s| !s.contains(&pe)) {
                        p.errors.push(MapRowError {
                            source_table: "BILLSDEPOSITS_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "PAYEEID={pe} nie je v PAYEE_V1 — plán väzí na neexistujúcom príjemcovi (karta WI 237)"
                            ),
                        });
                        row_ok = false;
                    }
                }
                let cat = col_idx(&row, "CATEGID").and_then(|i| cell_i64(&row, i));
                if let Some(c) = cat.filter(|c| *c != -1) {
                    // -1 = nevyplnené / split (riadky v BUDGETSPLITTRANSACTIONS_V1)
                    if category_ids.as_ref().is_some_and(|s| !s.contains(&c)) {
                        p.errors.push(MapRowError {
                            source_table: "BILLSDEPOSITS_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "CATEGID={c} nie je v CATEGORY_V1/SUBCATEGORY_V1 — plán väzí na neexistujúcej kategórii (karta WI 237)"
                            ),
                        });
                        row_ok = false;
                    }
                }
                // peniaze (D-35/D-74/D-75): TRANSAMOUNT v mene ZDROJOVÉHO
                // účtu, mierka VŽDY zo zdroja (CURRENCYFORMATS_V1.SCALE),
                // nikdy tiché `2` (WI 222); jediné zaokrúhlenie
                // half-away-from-zero, každá nenulová strata do reportu.
                let decimals = acc_id
                    .filter(|a| *a != -1)
                    .and_then(|a| account_decimals.get(&a).copied());
                // WI 248 (karta b): zdrojová noha — minor units + mierka
                // ZDROJOVÉHO účta pre TransferLeg; nikdy f64 (D-35)
                let mut from_minor: Option<i64> = None;
                if let Some(i) = col_idx(&row, "TRANSAMOUNT") {
                    match (cell_f64(&row, i), decimals) {
                        (Some(v), Some(d)) => match to_minor_units(v, d) {
                            Some((minor, delta_e6)) => {
                                from_minor = Some(minor);
                                if delta_e6 != 0 {
                                    p.roundings.push(RoundingNote {
                                        source_table: "BILLSDEPOSITS_V1",
                                        source_id: id,
                                        column: "TRANSAMOUNT",
                                        raw: cell_text(&row, i).unwrap_or_else(|| v.to_string()),
                                        minor_units: minor,
                                        delta_e6,
                                    });
                                }
                            }
                            None => {
                                p.errors.push(MapRowError {
                                    source_table: "BILLSDEPOSITS_V1",
                                    source_id: id,
                                    code: "mmex_amount_overflow",
                                    detail: format!("TRANSAMOUNT {v} mimo rozsahu i64 minor units"),
                                });
                                row_ok = false;
                            }
                        },
                        (Some(_), None) => {
                            p.errors.push(MapRowError {
                                source_table: "BILLSDEPOSITS_V1",
                                source_id: id,
                                code: "mmex_currency_missing",
                                detail: "zdrojový účet plánu nemá zistenú mierku zo zdroja — tichá mierka 2 je zakázaná (WI 222)".to_string(),
                            });
                            row_ok = false;
                        }
                        (None, _) => {
                            p.errors.push(MapRowError {
                                source_table: "BILLSDEPOSITS_V1",
                                source_id: id,
                                code: "mmex_amount_unreadable",
                                detail: "TRANSAMOUNT nie je čitateľná ako číslo".to_string(),
                            });
                            row_ok = false;
                        }
                    }
                }
                // WI 248 (karta a–g): nohy prevodu aj pre plány
                // (BILLSDEPOSITS_V1 má rovnaké polia ako transakcia,
                // doc 1019 §3.9) — OBE nohy na i64 minor units cez mierku
                // PRÍSLUŠNÉ meny; prasknutý TOACCOUNTID už rieši kontrola
                // WI 237 vyššie (menovitý mmex_dangling_ref s ID); -1 =
                // nevyplnené, NIE dangling (karta g); neúplná noha
                // menovito (karta d); cieľová noha bez čitateľnej mierky
                // menovito transfer_toamount_scale_missing (karta e);
                // mimo rozsahu menovito mmex_amount_overflow (karta f).
                let to_cur_id = col_idx(&row, "TOCURRENCYID").and_then(|i| cell_i64(&row, i));
                let to_amt_idx =
                    col_idx(&row, "TOTRANSAMOUNT").or_else(|| col_idx(&row, "TOAMOUNT"));
                let to_amt_present = to_amt_idx.is_some_and(|i| cell_present(&row, i));
                let to_amt_raw = to_amt_idx.and_then(|i| cell_f64(&row, i));
                let has_target = to_acc.is_some_and(|t| t != -1);
                if has_target {
                    legs_toaccountid += 1;
                }
                if to_amt_present {
                    legs_toamount += 1;
                }
                // (d) neúplná noha: TOAMOUNT bez TOACCOUNTID (alebo
                // naopak) = HLÁSENÉ menovito, nie ticho preskočené
                if has_target != to_amt_present {
                    p.warnings.push(format!(
                        "transfer_leg_incomplete: BILLSDEPOSITS_V1 id={id} TOACCOUNTID={} / TOTRANSAMOUNT={} — jedna noha prevodu chýba; hlásené menovito, nie ticho preskočené (karta WI 248 d; -1 = nevyplnené, doc 1019 §3.9)",
                        match to_acc {
                            None => "chýba/NULL".to_string(),
                            Some(t) => t.to_string(),
                        },
                        if to_amt_present { "prítomná" } else { "chýba/NULL" },
                    ));
                }
                // (b/e/f) cieľová noha: mierka z TOCURRENCYID ak existuje,
                // inak z meny cieľového účta — prevod na i64 minor units
                let to_decimals = to_cur_id
                    .filter(|c| *c != -1)
                    .and_then(|c| currencies.get(&c).and_then(|cur| cur.decimals))
                    .or_else(|| {
                        to_acc
                            .filter(|t| *t != -1)
                            .and_then(|t| account_decimals.get(&t).copied())
                    });
                let mut to_minor: Option<i64> = None;
                if has_target && to_amt_present {
                    match (to_amt_raw, to_decimals) {
                        (Some(v), Some(d)) => match to_minor_units(v, d) {
                            Some((minor, delta_e6)) => {
                                to_minor = Some(minor);
                                if delta_e6 != 0 {
                                    p.roundings.push(RoundingNote {
                                        source_table: "BILLSDEPOSITS_V1",
                                        source_id: id,
                                        column: "TOTRANSAMOUNT",
                                        raw: cell_text(&row, to_amt_idx.unwrap_or(0))
                                            .unwrap_or_else(|| v.to_string()),
                                        minor_units: minor,
                                        delta_e6,
                                    });
                                }
                            }
                            None => {
                                p.errors.push(MapRowError {
                                    source_table: "BILLSDEPOSITS_V1",
                                    source_id: id,
                                    code: "mmex_amount_overflow",
                                    detail: format!(
                                        "TOTRANSAMOUNT {v} mimo rozsahu i64 minor units pri mierke {d} desatinných miest (karta WI 248 f)"
                                    ),
                                });
                                row_ok = false;
                            }
                        },
                        (Some(_), None) => {
                            p.errors.push(MapRowError {
                                source_table: "BILLSDEPOSITS_V1",
                                source_id: id,
                                code: "transfer_toamount_scale_missing",
                                detail: "cieľová noha prevodu nemá čitateľnú mierku v CURRENCYFORMATS_V1 (TOCURRENCYID ani mena cieľového účta) — TOTRANSAMOUNT sa NEPREVEDIE na minor units; tichá mierka 2 je zakázaná (WI 222; karta WI 248 e, vzor account_initialbal_scale_missing WI 247)".to_string(),
                            });
                            row_ok = false;
                        }
                        (None, _) => {
                            p.errors.push(MapRowError {
                                source_table: "BILLSDEPOSITS_V1",
                                source_id: id,
                                code: "mmex_amount_unreadable",
                                detail: "TOTRANSAMOUNT nie je čitateľná ako číslo (karta WI 248; vzor mmex_amount_unreadable WI 223)".to_string(),
                            });
                            row_ok = false;
                        }
                    }
                }
                // (a) záznam nohy prevodu — náhľad exposes both legs in
                // minor units (iba SELECT, nič sa nespája ani nezapíše)
                if has_target || to_amt_present {
                    p.transfer_legs.push(TransferLeg {
                        source_table: "BILLSDEPOSITS_V1",
                        source_id: id,
                        to_account_id: to_acc,
                        from_minor,
                        to_minor,
                        from_decimals: decimals,
                        to_decimals,
                        in_trash,
                    });
                }
                if row_ok {
                    propose("fin_schedule", &mut p.map_records, "BILLSDEPOSITS_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        // WI 248 (karta a): prítomnosť nohy prevodu hlásená menovito s
        // POČTOM — nikdy ticho preskočená (vzor split_rows_present WI 244)
        if legs_toaccountid + legs_toamount > 0 {
            p.warnings.push(format!(
                "transfer_legs_present: BILLSDEPOSITS_V1 rows_with_toaccountid={legs_toaccountid} rows_with_totransamount={legs_toamount} — zdroj obsahuje nohy prevodu (doc 1019 §3.9; karta WI 248 a: hlásené menovito s počtom, nie ticho preskočené)"
            ));
        }
        // WI 237: menovité zhrnutie REPEATS do náhľadu (zoradené, deterministické)
        let mut named: Vec<(String, usize)> = repeats_named.into_iter().collect();
        named.sort_by(|a, b| a.0.cmp(&b.0));
        p.schedule_repeats_named = named;
        p.counts.push(TableCount {
            source_table: "BILLSDEPOSITS_V1",
            total,
            mapped,
            errors,
            trash,
        });
        // WI 233: BUDGETSPLITTRANSACTIONS_V1 = riadky rozdelenia PLÁNOVANÝCH
        // transakcií (doc 1019 §3.9): TRANSID → BDID, CATEGID,
        // SPLITTRANSAMOUNT. Prasknutý TRANSID/CATEGID = menovitý
        // mmex_dangling_ref; súčty splitov cez i64 checked_add (nikdy f64,
        // D-35); miera zo základnej meny zdroja, nikdy tiché `2` (WI 222).
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        // WI 242 (N3): mapa TRANSID → bežečný súčet minor units. SLÚŽI LEN na
        // overflow guard — `checked_add` potrebuje predchádzajúcu hodnotu per
        // TRANSID (D-35: nikdy f64). Jej hodnoty sa NEPRENOTÁVAJÚ do reportu:
        // náhľad súčty splitov nevypisuje, preto mapa zomiera spolu s touto
        // sekciou. Držať súčty „pre istotu“ ďalej by bolo mŕtve ukladanie,
        // ktoré sľubuje informáciu, ktorú nik nečíta.
        let mut bsplit_sum_guard: HashMap<i64, i64> = HashMap::new();
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut bsplit_id_col = false;
        if let Some(rows) = rows_of(conn, "BUDGETSPLITTRANSACTIONS_V1", &mut p) {
            for row in rows {
                total += 1;
                // WI 526 (KROK 3): ID z MENA `SPLITTRANSID`, NIE z pozície 0.
                // Tá istá entita sa v tomto module čítala dvoma spôsobmi
                // naraz — tu po pozícii, nižšie v sekcii 7 menom cez
                // `id_set_silent`. Pozícia bola redundantná a je zahodená;
                // zostáva jedno `row_id_of` (rozhodnutie #6017).
                let id = match row_id_of(&row, "BUDGETSPLITTRANSACTIONS_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(
                            &mut p,
                            "BUDGETSPLITTRANSACTIONS_V1",
                            e,
                            &mut bsplit_id_col,
                            total,
                        );
                        errors += 1;
                        continue;
                    }
                };
                let trans_id = col_idx(&row, "TRANSID").and_then(|i| cell_i64(&row, i));
                // WI 242 (N3): `filter` + let-else — za týmto bodom je TRANSID
                // istotne `Some` a platný (bd_ids), takže mŕtvy fallback
                // `unwrap_or_default()` pri sčítaní nie je potrebný.
                let Some(t) = trans_id.filter(|t| bd_ids.contains(t)) else {
                    p.errors.push(MapRowError {
                        source_table: "BUDGETSPLITTRANSACTIONS_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "TRANSID {trans_id:?} nie je v BILLSDEPOSITS_V1 — split plánovanej transakcie bez plánu (doc 1019 §3.9; karta WI 233)"
                        ),
                    });
                    errors += 1;
                    continue;
                };
                if let (Some(set), Some(i)) = (&category_ids, col_idx(&row, "CATEGID")) {
                    if let Some(c) = cell_i64(&row, i) {
                        if c != -1 && !set.contains(&c) {
                            p.errors.push(MapRowError {
                                source_table: "BUDGETSPLITTRANSACTIONS_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "CATEGID={c} nie je v CATEGORY_V1/SUBCATEGORY_V1 — split bez kategórie (karta WI 233)"
                                ),
                            });
                            errors += 1;
                            continue;
                        }
                    }
                }
                if let Some(i) = col_idx(&row, "SPLITTRANSAMOUNT") {
                    if let Some(v) = cell_f64(&row, i) {
                        match base_decimals {
                            Some(d) => match to_minor_units(v, d) {
                                Some((minor, delta_e6)) => {
                                    if delta_e6 != 0 {
                                        p.roundings.push(RoundingNote {
                                            source_table: "BUDGETSPLITTRANSACTIONS_V1",
                                            source_id: id,
                                            column: "SPLITTRANSAMOUNT",
                                            raw: cell_text(&row, i)
                                                .unwrap_or_else(|| v.to_string()),
                                            minor_units: minor,
                                            delta_e6,
                                        });
                                    }
                                    match bsplit_sum_guard.get(&t).copied() {
                                        Some(cur) => match cur.checked_add(minor) {
                                            Some(s) => {
                                                bsplit_sum_guard.insert(t, s);
                                            }
                                            None => {
                                                p.errors.push(MapRowError {
                                                    source_table: "BUDGETSPLITTRANSACTIONS_V1",
                                                    source_id: id,
                                                    code: "budget_split_sum_overflow",
                                                    detail: format!(
                                                        "súčet splitov TRANSID={t} prerieši i64 minor units — sčítavam {cur} + {minor} (i64 checked_add, nikdy f64)"
                                                    ),
                                                });
                                                errors += 1;
                                                continue;
                                            }
                                        },
                                        None => {
                                            bsplit_sum_guard.insert(t, minor);
                                        }
                                    }
                                }
                                None => {
                                    p.errors.push(MapRowError {
                                        source_table: "BUDGETSPLITTRANSACTIONS_V1",
                                        source_id: id,
                                        code: "mmex_amount_overflow",
                                        detail: format!(
                                            "SPLITTRANSAMOUNT {v} mimo rozsahu i64 minor units"
                                        ),
                                    });
                                    errors += 1;
                                    continue;
                                }
                            },
                            None => {
                                if !budget_scale_warned {
                                    budget_scale_warned = true;
                                    p.warnings.push(
                                        "budget_scale_missing: základná mena knihy (INFOTABLE_V1 BASECURRENCYID → CURRENCYFORMATS_V1.SCALE) nie je zistená — sumy rozpočtov/splitov sa v náhľade neprevedú; tichá mierka 2 je zakázaná (WI 222)".to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
                propose(
                    "fin_schedule_split",
                    &mut p.map_records,
                    "BUDGETSPLITTRANSACTIONS_V1",
                    id,
                );
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "BUDGETSPLITTRANSACTIONS_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
    }

    // --- 9) rozpočty: BUDGETYEAR_V1 → fin_budget_period,
    //        BUDGETTABLE_V1 → fin_budget_entry --------------------------------
    // WI 233: BUDGETYEARNAME „2026“/„2026-03“ je ⚠ (doc §3.10) — neznámy
    // tvar = menovité varovanie; prasknutý BUDGETYEARID/CATEGID/SUBCATEGID
    // = menovitý mmex_dangling_ref; starý model CATEGID+SUBCATEGID vs. nový
    // s PARENTID zisťujem podľa stĺpca v zdroji, neznáma kombinácia je
    // varovanie `budget_category_model_ambiguous`, NIE tichá domnienka;
    // AMOUNT sa prevádza VŽDY podľa SCALE základnej meny zo zdroja (WI 222),
    // jediné zaokrúhlenie half-away-from-zero, každá nenulová strata do
    // reportu; znamienko AMOUNT je ⚠ → hlásim `budget_sign_unverified`.
    {
        let mut budgetyear_ids: HashSet<i64> = HashSet::new();
        let mut total = 0usize;
        let mut mapped = 0usize;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut by_id_col = false;
        let mut errors = 0usize;
        if let Some(rows) = rows_of(conn, "BUDGETYEAR_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "BUDGETYEAR_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "BUDGETYEAR_V1", e, &mut by_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                budgetyear_ids.insert(id);
                if let Some(i) = col_idx(&row, "BUDGETYEARNAME") {
                    let name = cell_text(&row, i).unwrap_or_default();
                    let b = name.as_bytes();
                    let year_like = b.len() == 4 && b.iter().all(|c| c.is_ascii_digit());
                    let month_like = b.len() == 7
                        && b[4] == b'-'
                        && b[..4].iter().all(|c| c.is_ascii_digit())
                        && b[5..].iter().all(|c| c.is_ascii_digit())
                        && name[5..]
                            .parse::<u32>()
                            .is_ok_and(|m| (1..=12).contains(&m));
                    if !year_like && !month_like {
                        p.warnings.push(format!(
                            "budgetyear_name_unknown: BUDGETYEAR_V1 id={id} BUDGETYEARNAME '{name}' nie je „2026“ (ročný) ani „2026-03“ (mesačný) — tvar je doc 1019 §3.10 „⚠ overiť“"
                        ));
                    }
                }
                propose("fin_budget_period", &mut p.map_records, "BUDGETYEAR_V1", id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "BUDGETYEAR_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut sign_warned = false;
        // WI 242 (N2): varovanie o chýbajúcej CATEGORY_V1 povie raz za
        // tabuľku, NIE per riadok (rovnaká konvencia ako `budget_scale_warned`
        // a `repeats_col_missing_warned`).
        let mut budget_category_table_warned = false;
        // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
        let mut bt_id_col = false;
        if let Some(rows) = rows_of(conn, "BUDGETTABLE_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match row_id_of(&row, "BUDGETTABLE_V1") {
                    Ok(v) => v,
                    Err(e) => {
                        report_row_id_error(&mut p, "BUDGETTABLE_V1", e, &mut bt_id_col, total);
                        errors += 1;
                        continue;
                    }
                };
                let mut row_ok = true;
                // BUDGETYEARID musí existovať v BUDGETYEAR_V1
                let year_id = col_idx(&row, "BUDGETYEARID").and_then(|i| cell_i64(&row, i));
                if !year_id.is_some_and(|y| budgetyear_ids.contains(&y)) {
                    p.errors.push(MapRowError {
                        source_table: "BUDGETTABLE_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "BUDGETYEARID={year_id:?} nie je v BUDGETYEAR_V1 — rozpočtová položka bez obdobia (karta WI 233)"
                        ),
                    });
                    row_ok = false;
                }
                // kategória: starý model = stĺpec SUBCATEGID v zdroji
                // (doc 1019 §2: staršie verzie mali podkategórie v
                // SUBCATEGORY_V1), nový model = CATEGID s PARENTID.
                // Tvar zisťujem podľa zdroja, NIE domnienkou.
                if let Some(si) = col_idx(&row, "SUBCATEGID") {
                    let cat = col_idx(&row, "CATEGID").and_then(|i| cell_i64(&row, i));
                    let sub = cell_i64(&row, si);
                    // WI 242 (N2): chýbajúca cieľová tabuľka sa NESMIE tváriť
                    // ako overená. `cat_parent_ids` je `None`, keď CATEGORY_V1
                    // v zdroji nie je → membership kontrola sa PRESKOČÍ
                    // (žiadna per-riadková chyba) a hlási sa JEDNO menovité
                    // varovanie raz za tabuľku. Presne tá istá konvencia ako
                    // TAGLINK (`known = None` → „tabuľka chýba — overenie nie
                    // je možné“) a BILLSDEPOSITS (`id_set_silent` → `Option`).
                    // Sentinel `-1` sa naproti tomu spracováva NEZÁVISLE od
                    // prítomnosti tabuľky: v STAROM modeli je CATEGID priamo
                    // kategória, takže `-1` tu nie je platné „nevyplnené“
                    // (na rozdiel od nového modelu s PARENTID, kde -1 =
                    // nevyplnené, doc 1019 §3) → rozpočet bez kategórie je
                    // menovitá chyba. `-1` na SUBCATEGID znamená len „kategória
                    // bez podkategórie“ → OK (viď match nižšie).
                    if let Some(c) = cat {
                        if c == -1 {
                            p.errors.push(MapRowError {
                                source_table: "BUDGETTABLE_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: "CATEGID=-1 v starom modeli CATEGID+SUBCATEGID (doc 1019 §2/§3.10) — rozpočtová položka bez kategórie; -1 je sentinel „nevyplnené“ len v novom modeli s PARENTID, v starom modeli je CATEGID samotná kategória (karta WI 242)".to_string(),
                            });
                            row_ok = false;
                        } else if cat_parent_ids.as_ref().is_some_and(|s| !s.contains(&c)) {
                            p.errors.push(MapRowError {
                                source_table: "BUDGETTABLE_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "CATEGID={c} nie je v CATEGORY_V1 (starý model CATEGID+SUBCATEGID, doc 1019 §2/§3.10) — karta WI 233"
                                ),
                            });
                            row_ok = false;
                        } else if cat_parent_ids.is_none() && !budget_category_table_warned {
                            budget_category_table_warned = true;
                            p.warnings.push(
                                "budget_category_table_missing: CATEGORY_V1 v zdroji neexistuje — CATEGID starého modelu (CATEGID+SUBCATEGID) v BUDGETTABLE_V1 sa nedá overiť; membership kontrola sa preskočila, z chýbajúcej tabuľky NIE je prasknutá referencia a riadky sa mapujú ďalej (karta WI 242 N2; konvencia TAGLINK/BILLSDEPOSITS)".to_string(),
                            );
                        }
                    }
                    match sub {
                        Some(s) if s != -1 => {
                            if cat_sub_ids.as_ref().is_some_and(|set| set.contains(&s)) {
                                // OK: starý model kompletný
                            } else if cat_sub_ids.is_none() {
                                // stĺpec SUBCATEGID tu je, ale SUBCATEGORY_V1
                                // tabuľka v zdroji nie je — starý/new model
                                // kombinácia, ktorú nepoznám → varovanie,
                                // NIE tichá domnienka ani tichá filtrácia.
                                // WI 241: tvar modelu rozpoznáva ZDIEĽANÝ
                                // kód `category_model_shape` (jedno
                                // rozpoznávanie s kategóriovou vetvou),
                                // nekopíruje sa.
                                p.warnings.push(format!(
                                    "budget_category_model_ambiguous: BUDGETTABLE_V1 id={id} má SUBCATEGID={s}, ale SUBCATEGORY_V1 v zdroji nie je (tvar kategóriového modelu zdroja: {} — rozpoznané zdieľaným kódom category_model_shape, WI 241/WI 233) — neznáma kombinácia, mapujem s varovaním (karta WI 233)",
                                    cat_shape.label()
                                ));
                            } else {
                                p.errors.push(MapRowError {
                                    source_table: "BUDGETTABLE_V1",
                                    source_id: id,
                                    code: "mmex_dangling_ref",
                                    detail: format!(
                                        "SUBCATEGID={s} nie je v SUBCATEGORY_V1 — starý model rozpočtu s prasknutou podkategóriou (karta WI 233)"
                                    ),
                                });
                                row_ok = false;
                            }
                        }
                        _ => {} // -1 / nevyplnené = len rodič (doc §3)
                    }
                } else if let (Some(set), Some(i)) = (&category_ids, col_idx(&row, "CATEGID")) {
                    if let Some(c) = cell_i64(&row, i) {
                        if c != -1 && !set.contains(&c) {
                            p.errors.push(MapRowError {
                                source_table: "BUDGETTABLE_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "CATEGID={c} nie je v CATEGORY_V1/SUBCATEGORY_V1 — rozpočtová položka bez kategórie (karta WI 233)"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                }
                if let Some(i) = col_idx(&row, "PERIOD") {
                    let per = cell_text(&row, i).unwrap_or_default();
                    const OK: [&str; 9] = [
                        "None",
                        "Weekly",
                        "Bi-Weekly",
                        "Monthly",
                        "Bi-Monthly",
                        "Quarterly",
                        "Half-Yearly",
                        "Yearly",
                        "Daily",
                    ];
                    if !OK.contains(&per.as_str()) {
                        p.warnings.push(format!(
                            "budget_unknown_period: BUDGETTABLE_V1 id={id} PERIOD '{per}' mimo doc 1019 §3.10"
                        ));
                    }
                }
                // AMOUNT: mierka VŽDY zo zdroja (základná mena knihy);
                // zaokrúhlenie half-away-from-zero, nenulová strata do reportu
                if let Some(i) = col_idx(&row, "AMOUNT") {
                    if let Some(v) = cell_f64(&row, i) {
                        if !sign_warned {
                            sign_warned = true;
                            p.warnings.push(
                                "budget_sign_unverified: znamienko AMOUNT (príjem kladný / výdavok záporný) je doc 1019 §3.10 „⚠ overiť“ — náhľad znamienko nepretavuje".to_string(),
                            );
                        }
                        match base_decimals {
                            Some(d) => match to_minor_units(v, d) {
                                Some((minor, delta_e6)) => {
                                    if delta_e6 != 0 {
                                        p.roundings.push(RoundingNote {
                                            source_table: "BUDGETTABLE_V1",
                                            source_id: id,
                                            column: "AMOUNT",
                                            raw: cell_text(&row, i)
                                                .unwrap_or_else(|| v.to_string()),
                                            minor_units: minor,
                                            delta_e6,
                                        });
                                    }
                                }
                                None => {
                                    p.errors.push(MapRowError {
                                        source_table: "BUDGETTABLE_V1",
                                        source_id: id,
                                        code: "mmex_amount_overflow",
                                        detail: format!("AMOUNT {v} mimo rozsahu i64 minor units"),
                                    });
                                    row_ok = false;
                                }
                            },
                            None => {
                                if !budget_scale_warned {
                                    budget_scale_warned = true;
                                    p.warnings.push(
                                        "budget_scale_missing: základná mena knihy (INFOTABLE_V1 BASECURRENCYID → CURRENCYFORMATS_V1.SCALE) nie je zistená — sumy rozpočtov/splitov sa v náhľade neprevedú; tichá mierka 2 je zakázaná (WI 222)".to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
                if row_ok {
                    propose("fin_budget_entry", &mut p.map_records, "BUDGETTABLE_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "BUDGETTABLE_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
    }

    // --- 10) majetok: ASSETS_V1 → fin_asset (VALUE v mene CURRENCYID) -------
    // WI 232: ASSETSTATUS/VALUECHANGEMODE/VALUECHANGE (doc 1019 §3.11)
    // overené menovitými varovaniami; CURRENCYID prasknutý = mmex_dangling_ref;
    // z majetku NEVZNIKÁ transakcia (transakcie majetku idú cez TRANSLINK_V1).
    let mut asset_ids: HashSet<i64> = HashSet::new();
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        if let Some(rows) = rows_of(conn, "ASSETS_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                asset_ids.insert(id);
                let mut row_ok = true;
                // STARTDATE (doc 1019 §3.11)
                if let Some(i) = col_idx(&row, "STARTDATE") {
                    if let Some(d) = cell_text(&row, i) {
                        if !valid_mmex_date(&d) {
                            p.errors.push(MapRowError {
                                source_table: "ASSETS_V1",
                                source_id: id,
                                code: "mmex_bad_date",
                                detail: format!(
                                    "STARTDATE '{d}' nie je YYYY-MM-DD ani YYYY-MM-DDTHH:MM:SS"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                }
                // ASSETSTATUS: doc 1019 §3.11 = Open/Closed. Karta WI 232
                // spomína skratky ""/R/V/F/D — tie patria transakcii (§3.2);
                // neznáma hodnota (R/V/F/D nevynímajúc) = menovité varovanie.
                if let Some(i) = col_idx(&row, "ASSETSTATUS") {
                    let s = cell_text(&row, i).unwrap_or_default();
                    if !matches!(s.as_str(), "Open" | "Closed") {
                        p.warnings.push(format!(
                            "asset_unknown_status: ASSETS_V1 id={id} ASSETSTATUS '{s}' nie je Open/Closed (doc 1019 §3.11) — nevytváram z toho transakciu"
                        ));
                    }
                }
                if let Some(i) = col_idx(&row, "VALUECHANGEMODE") {
                    let s = cell_text(&row, i).unwrap_or_default();
                    if !s.is_empty() && !matches!(s.as_str(), "Percentage" | "Linear") {
                        p.warnings.push(format!(
                            "asset_unknown_valuechangemode: ASSETS_V1 id={id} VALUECHANGEMODE '{s}' nie je Percentage/Linear (doc 1019 §3.11)"
                        ));
                    }
                }
                if let Some(i) = col_idx(&row, "VALUECHANGE") {
                    let s = cell_text(&row, i).unwrap_or_default();
                    if !s.is_empty()
                        && !matches!(s.as_str(), "None" | "Appreciates" | "Depreciates")
                    {
                        p.warnings.push(format!(
                            "asset_unknown_valuechange: ASSETS_V1 id={id} VALUECHANGE '{s}' nie je None/Appreciates/Depreciates (doc 1019 §3.11)"
                        ));
                    }
                }
                // CURRENCYID: prasknutá referencia na CURRENCYFORMATS_V1
                let cur = col_idx(&row, "CURRENCYID").and_then(|k| cell_i64(&row, k));
                if !cur.is_some_and(|c| currencies.contains_key(&c)) {
                    p.errors.push(MapRowError {
                        source_table: "ASSETS_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "CURRENCYID {cur:?} nie je v CURRENCYFORMATS_V1 — prasknutá referencia majetku (karta WI 232)"
                        ),
                    });
                    row_ok = false;
                }
                // VALUE v mene CURRENCYID — mierka VŽDY zo zdroja
                if let Some(i) = col_idx(&row, "VALUE") {
                    if let Some(v) = cell_f64(&row, i) {
                        match cur
                            .and_then(|c| currencies.get(&c))
                            .and_then(|c| c.decimals)
                        {
                            Some(d) => {
                                if let Some((minor, delta_e6)) = to_minor_units(v, d) {
                                    if delta_e6 != 0 {
                                        p.roundings.push(RoundingNote {
                                            source_table: "ASSETS_V1",
                                            source_id: id,
                                            column: "VALUE",
                                            raw: cell_text(&row, i)
                                                .unwrap_or_else(|| v.to_string()),
                                            minor_units: minor,
                                            delta_e6,
                                        });
                                    }
                                }
                            }
                            None => {
                                // mena chýba → už je mmex_dangling_ref;
                                // SCALE neplatný → už je mmex_bad_scale;
                                // tu len menovité varovanie o neprevedení
                                p.warnings.push(format!(
                                    "asset_scale_unknown: ASSETS_V1 id={id} — CURRENCYID nemá mierku zo zdroja; hodnota sa v náhľade neprevedie (tichá 2 zakázaná)"
                                ));
                            }
                        }
                    }
                }
                if row_ok {
                    propose("fin_asset", &mut p.map_records, "ASSETS_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "ASSETS_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
    }

    // --- 11) akcie: STOCK_V1 → fin_stock, STOCKHISTORY_V1 → fin_price,
    //        SHAREINFO_V1 → fin_trade -----------------------------------------
    // WI 232: HELDAT → účet (inak mmex_dangling_ref), PURCHASEDATE dátum,
    // ceny (PURCHASEPRICE/CURRENTPRICE/VALUE/COMMISSION) v miere účtu HELDAT
    // (doc 1019 §3.12 neuvádza CURRENCYID STOCKu — predpoklad hlásený
    // menovitým varovaním, nikdy tichá 2). STOCKHISTORY viaže karta na
    // STOCKID, doc §3.12 na SYMBOL — overujeme oboje podľa zdroja.
    let mut stock_ids: HashSet<i64> = HashSet::new();
    let mut stock_scale: HashMap<i64, Option<u32>> = HashMap::new(); // STOCKID → mierka
    let mut symbol_scale: HashMap<String, Option<u32>> = HashMap::new(); // SYMBOL → mierka
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut scale_assumption_reported = false;
        if let Some(rows) = rows_of(conn, "STOCK_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                stock_ids.insert(id);
                let mut row_ok = true;
                // HELDAT → investičný účet (doc 1019 §3.12); prasknutá
                // referencia = menovitá chyba, nie tiché preskočenie
                let heldat = col_idx(&row, "HELDAT").and_then(|i| cell_i64(&row, i));
                if !heldat.is_some_and(|h| h != -1 && account_ids.contains(&h)) {
                    p.errors.push(MapRowError {
                        source_table: "STOCK_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "HELDAT {heldat:?} nie je v ACCOUNTLIST_V1 — akcia nemá investičný účet (doc 1019 §3.12; -1 = nevyplnené)"
                        ),
                    });
                    row_ok = false;
                }
                // PURCHASEDATE
                if let Some(i) = col_idx(&row, "PURCHASEDATE") {
                    if let Some(d) = cell_text(&row, i) {
                        if !valid_mmex_date(&d) {
                            p.errors.push(MapRowError {
                                source_table: "STOCK_V1",
                                source_id: id,
                                code: "mmex_bad_date",
                                detail: format!(
                                    "PURCHASEDATE '{d}' nie je YYYY-MM-DD ani YYYY-MM-DDTHH:MM:SS"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                }
                // SYMBOL — kľúč histórie cien (doc 1019 §3.12)
                let symbol = col_idx(&row, "SYMBOL")
                    .and_then(|i| cell_text(&row, i))
                    .unwrap_or_default();
                if symbol.trim().is_empty() {
                    p.warnings.push(format!(
                        "stock_missing_symbol: STOCK_V1 id={id} bez SYMBOL — história cien (doc 1019 §3.12) sa k nej nedá priradiť"
                    ));
                }
                // Miera cien: mena účtu HELDAT (jediná, ktorú akcia podľa
                // docu pozná) — predpoklad hlásený menovitým varovaním
                let decimals = heldat
                    .filter(|h| *h != -1)
                    .and_then(|h| account_decimals.get(&h).copied());
                if !scale_assumption_reported {
                    p.warnings.push(
                        "stock_scale_from_heldat: STOCK_V1 nemá v doc 1019 §3.12 CURRENCYID — mierku cien beriem z účtu HELDAT; ⚠ overiť na MMEX fixtures (WI 216: 8 slotov prázdnych)".to_string(),
                    );
                    scale_assumption_reported = true;
                }
                stock_scale.insert(id, decimals);
                if !symbol.trim().is_empty() {
                    match symbol_scale.entry(symbol.trim().to_string()) {
                        Entry::Occupied(mut e) => {
                            if *e.get() != decimals {
                                *e.get_mut() = None; // nejednoznačné → nepoužijem
                            }
                        }
                        Entry::Vacant(e) => {
                            e.insert(decimals);
                        }
                    }
                }
                for col in ["PURCHASEPRICE", "CURRENTPRICE", "VALUE", "COMMISSION"] {
                    if let Some(i) = col_idx(&row, col) {
                        if let Some(v) = cell_f64(&row, i) {
                            match decimals {
                                Some(d) => {
                                    if let Some((minor, delta_e6)) = to_minor_units(v, d) {
                                        if delta_e6 != 0 {
                                            p.roundings.push(RoundingNote {
                                                source_table: "STOCK_V1",
                                                source_id: id,
                                                column: col,
                                                raw: cell_text(&row, i)
                                                    .unwrap_or_else(|| v.to_string()),
                                                minor_units: minor,
                                                delta_e6,
                                            });
                                        }
                                    }
                                }
                                None => {
                                    p.warnings.push(format!(
                                        "stock_scale_unknown: STOCK_V1 id={id} — mierka nie je zistená ani cez HELDAT; {col} sa neprevedie (tichá 2 zakázaná, WI 222)"
                                    ));
                                }
                            }
                        }
                    }
                }
                if row_ok {
                    propose("fin_stock", &mut p.map_records, "STOCK_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "STOCK_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        if let Some(rows) = rows_of(conn, "STOCKHISTORY_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                let mut row_ok = true;
                // Karta WI 232: STOCKHISTORY nesie STOCKID; doc 1019 §3.12
                // menuje SYMBOL. Overím to, čo v zdroji skutočne JE:
                // neprázdny STOCKID > SYMBOL; stĺpec síce je, ale hodnota
                // chýba = menovitý mmex_dangling_ref, nie ticho.
                let mut scale: Option<u32> = None;
                let stockid_cell = col_idx(&row, "STOCKID").and_then(|i| cell_i64(&row, i));
                let symbol_cell = col_idx(&row, "SYMBOL").and_then(|i| cell_text(&row, i));
                if let Some(sid) = stockid_cell {
                    match stock_scale.get(&sid).copied() {
                        Some(d) => scale = d,
                        None => {
                            p.errors.push(MapRowError {
                                source_table: "STOCKHISTORY_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "STOCKID {sid} nie je v STOCK_V1 — cudzia akcia (karta WI 232: menovito)"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                } else if let Some(sym) = symbol_cell.as_deref() {
                    match symbol_scale.get(sym.trim()).copied() {
                        Some(d) => scale = d,
                        None => {
                            p.errors.push(MapRowError {
                                source_table: "STOCKHISTORY_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "SYMBOL '{sym}' nie je v STOCK_V1 — história cien bez akcie (doc 1019 §3.12)"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                } else if col_idx(&row, "STOCKID").is_some() || col_idx(&row, "SYMBOL").is_some() {
                    p.errors.push(MapRowError {
                        source_table: "STOCKHISTORY_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: "STOCKID ani SYMBOL nie sú vyplnené — história cien bez akcie (karta WI 232)".to_string(),
                    });
                    row_ok = false;
                } else {
                    p.warnings.push(format!(
                        "stock_history_no_link: STOCKHISTORY_V1 id={id} nemá STOCKID ani SYMBOL — referenciu neviem skontrolovať (nie tiché preskočenie)"
                    ));
                }
                // DATE
                if let Some(i) = col_idx(&row, "DATE") {
                    if let Some(d) = cell_text(&row, i) {
                        if !valid_mmex_date(&d) {
                            p.errors.push(MapRowError {
                                source_table: "STOCKHISTORY_V1",
                                source_id: id,
                                code: "mmex_bad_date",
                                detail: format!(
                                    "DATE '{d}' nie je YYYY-MM-DD ani YYYY-MM-DDTHH:MM:SS"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                }
                // VALUE = cena (doc 1019 §3.12) v miere akcie; nevedená
                // miera = menovité varovanie, nikdy tichá 2
                if let Some(i) = col_idx(&row, "VALUE") {
                    if let Some(v) = cell_f64(&row, i) {
                        match scale {
                            Some(d) => {
                                if let Some((minor, delta_e6)) = to_minor_units(v, d) {
                                    if delta_e6 != 0 {
                                        p.roundings.push(RoundingNote {
                                            source_table: "STOCKHISTORY_V1",
                                            source_id: id,
                                            column: "VALUE",
                                            raw: cell_text(&row, i)
                                                .unwrap_or_else(|| v.to_string()),
                                            minor_units: minor,
                                            delta_e6,
                                        });
                                    }
                                }
                            }
                            None => {
                                p.warnings.push(format!(
                                    "stock_history_scale_unknown: STOCKHISTORY_V1 id={id} — mierka ceny nie je zo zdroja; VALUE sa neprevedie (tichá 2 zakázaná)"
                                ));
                            }
                        }
                    }
                }
                if row_ok {
                    propose("fin_price", &mut p.map_records, "STOCKHISTORY_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "STOCKHISTORY_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        if let Some(rows) = rows_of(conn, "SHAREINFO_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                let mut row_ok = true;
                // CHECKINGACCOUNTID → peňažná transakcia (doc 1019 §3.12)
                let txn = col_idx(&row, "CHECKINGACCOUNTID").and_then(|i| cell_i64(&row, i));
                if !txn.is_some_and(|t| txn_ids.contains(&t)) {
                    p.errors.push(MapRowError {
                        source_table: "SHAREINFO_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "CHECKINGACCOUNTID {txn:?} nie je v CHECKINGACCOUNT_V1 — detail obchodu bez peňažnej transakcie (doc 1019 §3.12)"
                        ),
                    });
                    row_ok = false;
                }
                // SHARELOT → LOT (STOCK_V1); doc menuje pole, cieľ ⚠ overiť
                // → nevyriešený LOT je menovité varovanie, nie chyba
                if let Some(i) = col_idx(&row, "SHARELOT") {
                    let lot = cell_text(&row, i).unwrap_or_default();
                    let lot = lot.trim().to_string();
                    if !lot.is_empty() && lot != "-1" {
                        let resolved: Option<i64> = lot.parse().ok();
                        if !resolved.is_some_and(|l| stock_ids.contains(&l)) {
                            p.warnings.push(format!(
                                "shareinfo_lot_unresolved: SHAREINFO_V1 id={id} SHARELOT '{lot}' nie je STOCKID v STOCK_V1 — viazanie na LOT ⚠ overiť (doc 1019 §3.12)"
                            ));
                        }
                    }
                }
                // SHAREPRICE/SHARECOMMISSION: mena účtu viazanej transakcie
                let decimals = txn
                    .and_then(|t| txn_account.get(&t))
                    .and_then(|a| account_decimals.get(a).copied());
                for col in ["SHAREPRICE", "SHARECOMMISSION"] {
                    if let Some(i) = col_idx(&row, col) {
                        if let Some(v) = cell_f64(&row, i) {
                            match decimals {
                                Some(d) => {
                                    if let Some((minor, delta_e6)) = to_minor_units(v, d) {
                                        if delta_e6 != 0 {
                                            p.roundings.push(RoundingNote {
                                                source_table: "SHAREINFO_V1",
                                                source_id: id,
                                                column: col,
                                                raw: cell_text(&row, i)
                                                    .unwrap_or_else(|| v.to_string()),
                                                minor_units: minor,
                                                delta_e6,
                                            });
                                        }
                                    }
                                }
                                None => {
                                    p.warnings.push(format!(
                                        "shareinfo_scale_unknown: SHAREINFO_V1 id={id} — mierka z účtu viazanej transakcie nie je zistená; {col} sa neprevedie (tichá 2 zakázaná)"
                                    ));
                                }
                            }
                        }
                    }
                }
                if row_ok {
                    propose("fin_trade", &mut p.map_records, "SHAREINFO_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
        }
        p.counts.push(TableCount {
            source_table: "SHAREINFO_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
    }

    // --- 12) prepojenia: TRANSLINK_V1 → fin_txn_link ------------------------
    // WI 232: doc 1019 §3.14 viaže transakciu na záznam Asset/Stock (nie je
    // to prevod medzi účtami — ten je TRANSCODE=Transfer v §3.2). Prasknutá
    // transakcia aj prasknutý záznam (vrátane -1 = nevyplnené, §3) sú
    // menovitý mmex_dangling_ref; neznámy LINKTYPE je menovité varovanie.
    // WI 246: ten istý riadok môže niesť aj tvar PÁROVÉHO PRENOSU
    // (`TransID`/`ToTransID`) — prítomnosť tabuľky je HLÁSENÁ počtom,
    // oba konce musia existovať v CHECKINGACCOUNT_V1, sumy oboch strán
    // sa porovnávajú v i64 minor units a kôš sa počíta v `trash`.
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        let mut trash = 0usize;
        if let Some(rows) = rows_of(conn, "TRANSLINK_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                let mut row_ok = true;
                // WI 246 (karta d): kôš — `DELETEDTIME` (doc 1019 §3.14 ho
                // neuvádza → čítam schema-tolerantne, len ak v zdroji je) →
                // riadok sa mapuje a počíta sa v `TableCount.trash`,
                // nikdy hard delete (D-09).
                if col_idx(&row, "DELETEDTIME")
                    .and_then(|i| cell_text(&row, i))
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    trash += 1;
                }
                // WI 246 (karta b): tvar riadku zisťujem zo ZDROJA, nie
                // domnienkou — MMEX píše `TransID`/`ToTransID` s veľkým T a
                // `col_idx` matchuje názvy bez ohľadu na veľkosť písmen.
                let pair_a = col_idx(&row, "TRANSID").and_then(|i| cell_i64(&row, i));
                let pair_b = col_idx(&row, "TOTRANSID").and_then(|i| cell_i64(&row, i));
                let pair_row = pair_a.is_some() || pair_b.is_some();
                // Viazanie Asset/Stock (WI 232) kontrolujem len ak riadok
                // skutočne viaže — nesie CHECKINGACCOUNTID alebo LINKTYPE.
                // Párový riadok prenosu bez viazania NIE je prasknuté
                // viazanie; hlásiť ho takto by bola fikcia (karta WI 246).
                let binding_row = !pair_row
                    || col_idx(&row, "CHECKINGACCOUNTID")
                        .and_then(|i| cell_i64(&row, i))
                        .is_some()
                    || col_idx(&row, "LINKTYPE")
                        .and_then(|i| cell_text(&row, i))
                        .is_some_and(|s| !s.trim().is_empty());
                let txn = col_idx(&row, "CHECKINGACCOUNTID").and_then(|i| cell_i64(&row, i));
                if binding_row && !txn.is_some_and(|t| txn_ids.contains(&t)) {
                    p.errors.push(MapRowError {
                        source_table: "TRANSLINK_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "CHECKINGACCOUNTID {txn:?} nie je v CHECKINGACCOUNT_V1 — prepojenie bez transakcie (doc 1019 §3.14)"
                        ),
                    });
                    row_ok = false;
                }
                let lt = col_idx(&row, "LINKTYPE")
                    .and_then(|i| cell_text(&row, i))
                    .unwrap_or_default();
                let rec = col_idx(&row, "LINKRECORDID").and_then(|i| cell_i64(&row, i));
                match lt.as_str() {
                    "Asset" => {
                        if !rec.is_some_and(|r| asset_ids.contains(&r)) {
                            p.errors.push(MapRowError {
                                source_table: "TRANSLINK_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "LINKRECORDID {rec:?} (LINKTYPE Asset) nie je v ASSETS_V1 — -1 = nevyplnené (doc 1019 §3/§3.14)"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                    "Stock" => {
                        if !rec.is_some_and(|r| stock_ids.contains(&r)) {
                            p.errors.push(MapRowError {
                                source_table: "TRANSLINK_V1",
                                source_id: id,
                                code: "mmex_dangling_ref",
                                detail: format!(
                                    "LINKRECORDID {rec:?} (LINKTYPE Stock) nie je v STOCK_V1 — cudzí STOCKID, -1 = nevyplnené (doc 1019 §3/§3.14)"
                                ),
                            });
                            row_ok = false;
                        }
                    }
                    other => {
                        if binding_row {
                            p.warnings.push(format!(
                                "translink_unknown_linktype: TRANSLINK_V1 id={id} LINKTYPE '{other}' nie je Asset/Stock (doc 1019 §3.14) — cieľ referencie neviem skontrolovať"
                            ));
                        }
                    }
                }
                // WI 246 (karta b): PÁROVÝ PRENOS — `TransID`/`ToTransID`.
                // Jeden TRANSLINK riadok definuje pár NARAZ, preto stačí
                // per-riadok kontrola; chyby sa neduplikujú pre oba smery
                // (karta: „ak A→B existuje, B→A je ten istý link“).
                if pair_row {
                    // oba konce MUSIA existovať v CHECKINGACCOUNT_V1 —
                    // inak menovitá chyba s ID (vzor WI 232/244, D-64),
                    // nikdy tichá filtrácia
                    if !pair_a.is_some_and(|t| txn_ids.contains(&t)) {
                        p.errors.push(MapRowError {
                            source_table: "TRANSLINK_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "TransID {pair_a:?} nie je v CHECKINGACCOUNT_V1 — párový prenos bez transakcie A (doc 1019 §3.14; karta WI 246)"
                            ),
                        });
                        row_ok = false;
                    }
                    if !pair_b.is_some_and(|t| txn_ids.contains(&t)) {
                        p.errors.push(MapRowError {
                            source_table: "TRANSLINK_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "ToTransID {pair_b:?} nie je v CHECKINGACCOUNT_V1 — párový prenos bez transakcie B (doc 1019 §3.14; karta WI 246)"
                            ),
                        });
                        row_ok = false;
                    }
                    if let (Some(x), Some(y)) = (pair_a, pair_b) {
                        if x == y {
                            // osirotený pár: link na seba (karta b)
                            p.warnings.push(format!(
                                "translink_self_pair: TRANSLINK_V1 id={id} TransID == ToTransID == {x} — pár ukazuje na ten istý riadok CHECKINGACCOUNT_V1; sumy strán sa neporovnávajú (karta WI 246)"
                            ));
                        } else if txn_ids.contains(&x) && txn_ids.contains(&y) {
                            // WI 246 (karta c): SUMY OBOCH STRÁN. Oba konce
                            // sú riadky CHECKINGACCOUNT_V1 s vlastnou
                            // TRANSAMOUNT a menou. Mierka každého konca z
                            // `account_decimals` JEGO účtu — nikdy tiché 2
                            // (WI 222). Porovnávame |minor| v i64 (transfer
                            // má jednu stranu zápornú, doc 1019 §3.2).
                            let dec_a = txn_account
                                .get(&x)
                                .and_then(|acc| account_decimals.get(acc).copied());
                            let dec_b = txn_account
                                .get(&y)
                                .and_then(|acc| account_decimals.get(acc).copied());
                            // WI 256: štruktúrovaný OBSAH páru — údaje
                            // nohy ZNOVUPOUŽÍVAM z máp, ktoré táto sekcia
                            // už číta (txn_account / txn_transamount_minor /
                            // account_decimals / account_currency), žiadne
                            // druhé čítanie tabuliek. Sumy v i64 minor
                            // units (Option, lebo mierka môže byť
                            // nezistená — nikdy tiché `2`, WI 222).
                            let from_acc = txn_account.get(&x).copied();
                            let to_acc_leg = txn_account.get(&y).copied();
                            p.transfers_preview.push(TransferPreview {
                                trans_id: x,
                                to_trans_id: y,
                                from_account_id: from_acc,
                                to_account_id: to_acc_leg,
                                from_amount_minor: txn_transamount_minor.get(&x).copied(),
                                to_amount_minor: txn_transamount_minor.get(&y).copied(),
                                from_currency_id: from_acc
                                    .and_then(|a| account_currency.get(&a).copied()),
                                to_currency_id: to_acc_leg
                                    .and_then(|a| account_currency.get(&a).copied()),
                                scale_source_named: if dec_a.is_some() && dec_b.is_some() {
                                    TransferScaleSource::AccountCurrency
                                } else {
                                    TransferScaleSource::Unknown
                                },
                            });
                            if dec_a.is_none() || dec_b.is_none() {
                                // raz za link — bez mierky sa nedá previesť
                                // ani porovnať; f64 záchrana neexistuje (D-35)
                                p.warnings.push(format!(
                                    "translink_scale_unknown: TRANSLINK_V1 id={id} A id={x} {} B id={y} {} — mierka nie je zistená zo zdroja (CURRENCYFORMATS_V1.SCALE účtu); sumy prenosu sa v náhľade neporovnávajú; tichá mierka 2 je zakázaná (WI 222; D-35; karta WI 246)",
                                    if dec_a.is_none() { "bez mierky" } else { "s mierkou" },
                                    if dec_b.is_none() { "bez mierky" } else { "s mierkou" },
                                ));
                            } else {
                                match (txn_transamount_minor.get(&x), txn_transamount_minor.get(&y))
                                {
                                    (Some(ma), Some(mb)) => {
                                        // |minor| oboch strán; i128 preto,
                                        // lebo i64::MIN.abs() by panikoval —
                                        // náhľad cudzieho súboru nesmie spadnúť
                                        let aa = (*ma as i128).abs();
                                        let ab = (*mb as i128).abs();
                                        if aa != ab {
                                            p.warnings.push(format!(
                                                "translink_amount_mismatch: TRANSLINK_V1 id={id} link A id={x} minor={aa} B id={y} minor={ab} — |minor| oboch strán prenosu nesúhlasí (mierka zo zdroja CURRENCYFORMATS_V1.SCALE; i64 minor units, nikdy f64 — D-35; karta WI 246; vzor split_sum_mismatch WI 244)"
                                            ));
                                        }
                                    }
                                    (ma, mb) => {
                                        // koniec bez zmapovanej sumy = riadok
                                        // CHECKINGACCOUNT_V1 hlásí vlastnú
                                        // menovitú chybu; zhoda nie je
                                        // preukázateľná (vzor
                                        // split_sum_header_unreadable WI 244)
                                        p.warnings.push(format!(
                                            "translink_amount_unreadable: TRANSLINK_V1 id={id} link A id={x} {} B id={y} {} — koniec páru nemá sumu v i64 minor units (jeho riadok CHECKINGACCOUNT_V1 hlásí vlastnú chybu); zhoda strán prenosu nie je preukázateľná (karta WI 246)",
                                            if ma.is_some() { "s sumou" } else { "bez sumy" },
                                            if mb.is_some() { "s sumou" } else { "bez sumy" },
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                if row_ok {
                    propose("fin_txn_link", &mut p.map_records, "TRANSLINK_V1", id);
                    mapped += 1;
                } else {
                    errors += 1;
                }
            }
            if total > 0 {
                // WI 246 (karta a): prítomnosť TRANSLINK_V1 je HLÁSENÁ
                // menovitým varovaním s POČTOM riadkov — nikdy ticho
                // preskočená (vzor `split_rows_present` WI 244; počet je
                // aj v `TableCount`)
                p.warnings.push(format!(
                    "translink_rows_present: TRANSLINK_V1 rows={total} — zdroj obsahuje prepojenia/párové prenosy (doc 1019 §3.14; karta WI 246: hlásené, nie ticho preskočené)"
                ));
            }
        }
        p.counts.push(TableCount {
            source_table: "TRANSLINK_V1",
            total,
            mapped,
            errors,
            trash,
        });
    }

    // --- 13) vlastné polia: CUSTOMFIELD_V1 → fin_field_def,
    //        CUSTOMFIELDDATA_V1 → fin_field_value -----------------------------
    // WI 232: REFTYPE/TYPE podľa doc 1019 §3.15 (menovité varovania pri
    // neznámej hodnote); CUSTOMFIELDDATA.FIELDID MUSÍ existovať a REFID
    // MUSÍ existovať v tabuľke určenou REFTYPE pola — inak menovitý
    // mmex_dangling_ref (-1 = nevyplnené, §3), nikdy tichá filtrácia.
    {
        const REFTYPES: [&str; 6] = [
            "Transaction",
            "Stock",
            "Asset",
            "Bank Account",
            "Repeating Transaction",
            "Payee",
        ];
        const FIELD_TYPES: [&str; 8] = [
            "String",
            "Integer",
            "Decimal",
            "Boolean",
            "Date",
            "Time",
            "SingleChoice",
            "MultiChoice",
        ];
        let mut field_reftype: HashMap<i64, String> = HashMap::new();
        let mut total = 0usize;
        let mut mapped = 0usize;
        if let Some(rows) = rows_of(conn, "CUSTOMFIELD_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                let reftype = col_idx(&row, "REFTYPE")
                    .and_then(|i| cell_text(&row, i))
                    .unwrap_or_default();
                if !REFTYPES.contains(&reftype.as_str()) {
                    p.warnings.push(format!(
                        "customfield_unknown_reftype: CUSTOMFIELD_V1 id={id} REFTYPE '{reftype}' nie je v doc 1019 §3.15 — referenciu hodnôt neviem skontrolovať"
                    ));
                }
                let ftype = col_idx(&row, "TYPE")
                    .and_then(|i| cell_text(&row, i))
                    .unwrap_or_default();
                if !FIELD_TYPES.contains(&ftype.as_str()) {
                    p.warnings.push(format!(
                        "customfield_unknown_type: CUSTOMFIELD_V1 id={id} TYPE '{ftype}' nie je v doc 1019 §3.15 (String/Integer/Decimal/Boolean/Date/Time/SingleChoice/MultiChoice)"
                    ));
                }
                field_reftype.insert(id, reftype);
                if let Some(i) = col_idx(&row, "PROPERTIES") {
                    if cell_text(&row, i).is_some_and(|s| !s.trim().is_empty()) {
                        p.warnings.push(format!(
                            "customfield_properties_not_executed: CUSTOMFIELD_V1 id={id} má PROPERTIES (JSON s regexom) — z cudzieho súboru sa nespúšťa/nekompiluje (karta WI 223)"
                        ));
                    }
                }
                propose("fin_field_def", &mut p.map_records, "CUSTOMFIELD_V1", id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "CUSTOMFIELD_V1",
            total,
            mapped,
            errors: 0,
            trash: 0,
        });
        let mut total = 0usize;
        let mut mapped = 0usize;
        let mut errors = 0usize;
        if let Some(rows) = rows_of(conn, "CUSTOMFIELDDATA_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                let fid = col_idx(&row, "FIELDID").and_then(|i| cell_i64(&row, i));
                let reftype = fid.and_then(|f| field_reftype.get(&f)).cloned();
                let Some(reftype) = reftype else {
                    p.errors.push(MapRowError {
                        source_table: "CUSTOMFIELDDATA_V1",
                        source_id: id,
                        code: "mmex_dangling_ref",
                        detail: format!(
                            "FIELDID {fid:?} nie je v CUSTOMFIELD_V1 — hodnota bez definície pola (doc 1019 §3.15)"
                        ),
                    });
                    errors += 1;
                    continue;
                };
                // REFID podľa REFTYPE pola (doc 1019 §3.15)
                let refid = col_idx(&row, "REFID").and_then(|i| cell_i64(&row, i));
                let target: Option<(&'static str, bool)> = match reftype.as_str() {
                    "Transaction" => Some((
                        "CHECKINGACCOUNT_V1",
                        refid.is_some_and(|r| txn_ids.contains(&r)),
                    )),
                    "Stock" => Some(("STOCK_V1", refid.is_some_and(|r| stock_ids.contains(&r)))),
                    "Asset" => Some(("ASSETS_V1", refid.is_some_and(|r| asset_ids.contains(&r)))),
                    "Bank Account" => Some((
                        "ACCOUNTLIST_V1",
                        refid.is_some_and(|r| account_ids.contains(&r)),
                    )),
                    "Repeating Transaction" => Some((
                        "BILLSDEPOSITS_V1",
                        refid.is_some_and(|r| bd_ids.contains(&r)),
                    )),
                    "Payee" => Some(("PAYEE_V1", refid.is_some_and(|r| payee_ids.contains(&r)))),
                    _ => None,
                };
                match target {
                    Some((_, true)) => {}
                    Some((table, false)) => {
                        p.errors.push(MapRowError {
                            source_table: "CUSTOMFIELDDATA_V1",
                            source_id: id,
                            code: "mmex_dangling_ref",
                            detail: format!(
                                "REFID {refid:?} (REFTYPE {reftype}) nie je v {table} — -1 = nevyplnené (doc 1019 §3/§3.15)"
                            ),
                        });
                        errors += 1;
                        continue;
                    }
                    None => {
                        p.warnings.push(format!(
                            "customfield_data_ref_unchecked: CUSTOMFIELDDATA_V1 id={id} — REFTYPE '{reftype}' pola {fid:?} nie je známy, REFID {refid:?} sa nedá skontrolovať (nie tiché preskočenie)"
                        ));
                    }
                }
                propose(
                    "fin_field_value",
                    &mut p.map_records,
                    "CUSTOMFIELDDATA_V1",
                    id,
                );
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "CUSTOMFIELDDATA_V1",
            total,
            mapped,
            errors,
            trash: 0,
        });
    }

    // --- 14) prílohy: ATTACHMENT_V1 → fin_attachment (súbory nie sú v DB) ---
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        if let Some(rows) = rows_of(conn, "ATTACHMENT_V1", &mut p) {
            for row in rows {
                total += 1;
                if let Some(id) = cell_i64(&row, 0) {
                    propose("fin_attachment", &mut p.map_records, "ATTACHMENT_V1", id);
                    mapped += 1;
                }
            }
            if total > 0 {
                p.warnings.push(format!(
                    "attachments_files_not_in_db: {total} odkazov v ATTACHMENT_V1 — súbory prídu až z ZIP priečinka príloh (doc 1019 §3.16); chýbajúce súbory budú varovanie, nie chyba"
                ));
            }
        }
        p.counts.push(TableCount {
            source_table: "ATTACHMENT_V1",
            total,
            mapped,
            errors: 0,
            trash: 0,
        });
    }

    // --- 15) reporty: REPORT_V1 → fin_report (NEAKTÍVNY archív) -------------
    {
        let mut total = 0usize;
        let mut mapped = 0usize;
        if let Some(rows) = rows_of(conn, "REPORT_V1", &mut p) {
            for row in rows {
                total += 1;
                let id = match cell_i64(&row, 0) {
                    Some(v) => v,
                    None => continue,
                };
                let name = col_idx(&row, "REPORTNAME")
                    .and_then(|i| cell_text(&row, i))
                    .unwrap_or_else(|| format!("#{id}"));
                p.warnings.push(format!(
                    "report_archived_inactive: REPORT_V1 id={id} '{name}' — SQLCONTENT/LUACONTENT sa NIKDY nespúšťajú (doc 1019 §3.17); importuje sa ako neaktívny archív, treba prerobiť v Report builderi"
                ));
                propose("fin_report", &mut p.map_records, "REPORT_V1", id);
                mapped += 1;
            }
        }
        p.counts.push(TableCount {
            source_table: "REPORT_V1",
            total,
            mapped,
            errors: 0,
            trash: 0,
        });
    }

    // --- 16) nastavenia: INFOTABLE_V1 → fin_book_setting (len vybrané kľúče)
    {
        // WI 235: zoznam vybraných kľúčov DOSLOVNE podľa doc 1019 §3.7/§3.8
        // (§3.8: „Importujeme: základná mena, meno → názov knihy (návrh),
        // finančný rok, (presety CSV voliteľne)“; §4: „INFOTABLE_V1 →
        // fin_book_setting | len vybrané kľúče“). Presné názvy kľúčov sú v
        // docu „⚠ overiť presné kľúče na fixtures“ a MMEX fixtúra (WI 216)
        // stále chýba — preto mapujeme tieto päť a nič further:
        //   BASECURRENCYID          — základná mena (doc 1019 §3.7 ⚠)
        //   USERNAME                — meno → návrh názvu knihy (§3.8)
        //   FINANCIALYEARSTARTDAY   — začiatok finančného roka, deň (§3.8)
        //   FINANCIALYEARSTARTMONTH — začiatok finančného roka, mesiac (§3.8)
        //   DATEFORMAT              — formát dátumu (§3.8; uložený v
        //                             INFOTABLE, import ⚠ overiť)
        // „presety CSV voliteľne“ a kľúč `UID` (fingerprint, §4) majú
        // neoverený názov → neimportujeme ich a hlásime ich ako nemapované.
        const SELECTED: [&str; 5] = [
            "BASECURRENCYID",
            "USERNAME",
            "FINANCIALYEARSTARTDAY",
            "FINANCIALYEARSTARTMONTH",
            "DATEFORMAT",
        ];
        let selected: Vec<(usize, String)> = info
            .iter()
            .enumerate()
            .filter(|(_, (k, _))| SELECTED.iter().any(|s| k.eq_ignore_ascii_case(s)))
            .map(|(i, (k, _))| (i, k.clone()))
            .collect();
        // WI 235 (karta): menovité varovanie pri kľúčoch INFOTABLE_V1,
        // ktoré mapujeme na fin_book_setting len vybrané. Hlásime počty a
        // zoznam kľúčov — NIKDY hodnoty kľúčov (aj nevybrané kľúče môžu
        // niesť citlivé údaje).
        if !info.is_empty() {
            p.warnings.push(format!(
                "infotable_selected_keys_only: INFOTABLE_V1 — {} kľúčov, na fin_book_setting mapujeme LEN vybrané {} ({}); {} kľúčov sa neimportuje — ich hodnoty sa do reportu nedostávajú (doc 1019 §3.8/§4: len vybrané kľúče)",
                info.len(),
                selected.len(),
                SELECTED.join(", "),
                info.len() - selected.len()
            ));
        }
        if let Some(i) = p
            .counts
            .iter()
            .position(|c| c.source_table == "INFOTABLE_V1")
        {
            p.counts[i].mapped = selected.len();
        }
        for (i, _k) in selected {
            // source_id = poradie riadka v INFOTABLE_V1 (skutočné rid
            // nepoznáme — mená stĺpcov sú doc 1019 §3.8 „⚠ overiť“)
            propose(
                "fin_book_setting",
                &mut p.map_records,
                "INFOTABLE_V1",
                i as i64,
            );
        }
    }

    // --- 17) WI 235: tabuľky, ktoré zámerne NEimportujeme — hlásené
    //           menovito a POČTOM riadkov; hodnoty sa nikdy nečítajú.
    // doc 1019 §3.8 doslovne: „`SETTING_V1` (nastavenia vzhľadu) a
    // `USAGE_V1` (štatistika používania) **neimportujeme**“; §4:
    // „SETTING_V1, USAGE_V1 | — | neimportuje sa“. `ACCESSINFO` je podľa
    // docu stĺpec `ACCOUNTLIST_V1` (§3.1, sekcia 1); tabuľka rovnakého
    // mena sa počíta defenzívne (schema-agnosticky, WI 217). Počet beriem
    // iba z `SELECT COUNT(*)` — reťazec s heslom sa nedostane do procesu
    // ani do reportu (ani skrátený, ani hash).
    for (table, code, ref_doslovne) in [
        (
            "SETTING_V1",
            "setting_v1_not_imported",
            "doc 1019 §3.8/§4: nastavenia vzhľadu — neimportujeme",
        ),
        (
            "USAGE_V1",
            "usage_v1_not_imported",
            "doc 1019 §3.8/§4: štatistika používania — neimportujeme",
        ),
        (
            "ACCESSINFO_V1",
            "accessinfo_not_imported",
            "doc 1019 §3.1: prístupové údaje (často heslá!) — neimportovať predvolene",
        ),
    ] {
        if let Some(n) = count_rows(conn, table) {
            p.skipped_row_counts.push((table, n));
            p.warnings.push(format!(
                "{code}: {table} — {n} riadkov; NEimportuje sa ({ref_doslovne}). Hlásime iba počet — hodnoty riadkov sa nikdy nečítajú (SELECT COUNT(*)), nevypisujú ani nehášujú"
            ));
        }
    }

    // --- 18) WI 239: REPORT_V1 / ATTACHMENT_V1 a cudzie regexy — hlásené
    //           POČTOM a menovitými kódmi; obsah sa nikdy nečíta do
    //           reportu, regex sa nikdy nekompiluje.
    // doc 1019 §3.17 doslovne: „Nikdy nespúšťať“ (SQLCONTENT/LUACONTENT);
    // §3.16: ATTACHMENT_V1 sa páruje cez REFTYPE/REFID/FILENAME až pri
    // nahratí ZIP priečinka príloh (chýbajúce súbory = varovanie, nie
    // chyba — náhľad to nevie overiť); §3.4/§3.15: PAYEE_V1.PATTERN a
    // CUSTOMFIELD_V1.PROPERTIES (JSON s kľúčom `regex`) sú regexy z
    // cudzieho súboru — ich spúšťanie/kompilácia je náš licencia-gate
    // blokátor, preto náhľad zisťuje IBA prítomnosť (`IS NOT NULL`,
    // doslovne podľa karty) a hlási menovitý kód s POČTOM výskytov.
    // Jediná dotazovacia forma tu je `COUNT(*)`: do reportu sa nedostane
    // hodnota, ani jej dĺžka, hash či skrátený úryvok — iba číslo.
    for (table, key, code, ref_doslovne) in [
        (
            "REPORT_V1",
            "REPORT_V1",
            "report_content_never_executed",
            "doc 1019 §3.17 doslovne: „Nikdy nespúšťať“ — SQLCONTENT/LUACONTENT/TEMPLATECONTENT sa NIKDY nespúšťajú ani nevyhodnocujú; ukladá sa len neaktívny archív (názov/skupina/popis), WI 226",
        ),
        (
            "ATTACHMENT_V1",
            "ATTACHMENT_V1",
            "attachment_zip_missing",
            "doc 1019 §3.16: ZIP priečinka príloh nie je súčasťou .mmb — súbory sa dodávajú až pri nahratí; chýbajúce súbory budú varovanie, nie chyba. Náhľad ZIP nemá k dispozícii, preto hlási iba počet odkazov",
        ),
        (
            "ATTACHMENT_V1",
            "ATTACHMENT_V1",
            "attachment_reftype_unverified",
            "doc 1019 §3.16: REFTYPE (Transaction, Stock, Asset, Bank Account, Repeating Transaction, Payee) sa v náhľade overuje voči REFID len obmedzene — bez MMEX fixtúry (WI 216: 8 slotov prázdnych) je párovanie neoverené",
        ),
    ] {
        if let Some(n) = count_rows(conn, table) {
            if !p.never_executed_counts.iter().any(|(t, _)| *t == key) {
                p.never_executed_counts.push((key, n));
            }
            if n > 0 {
                p.warnings.push(format!(
                    "{code}: {table} — {n} riadkov; hlásené iba POČTOM (SELECT COUNT(*)) — hodnoty riadkov sa nikdy nečítajú do reportu, nevypisujú ani nehášujú ({ref_doslovne})"
                ));
            }
        }
    }
    for (table, column, key, ref_doslovne) in [
        (
            "PAYEE_V1",
            "PATTERN",
            "PAYEE_V1.PATTERN",
            "doc 1019 §3.4: vzory príjemcov (regex) prichádzajú z cudzieho súboru",
        ),
        (
            "CUSTOMFIELD_V1",
            "PROPERTIES",
            "CUSTOMFIELD_V1.PROPERTIES",
            "doc 1019 §3.15: PROPERTIES je JSON s vlastnosťami vrátane `regex` (⚠ názvy kľúčov overiť); počet je za celý stĺpec IS NOT NULL — kľúč `regex` v náhľade nerozlišujeme, aby sme JSON z cudzieho súboru nevyhodnocovali",
        ),
        (
            "CURRENCYFORMATS_V1",
            "PATTERN",
            "CURRENCYFORMATS_V1.PATTERN",
            "karta WI 249: PATTERN v CURRENCYFORMATS_V1 je cudzí regex (§3.13 „nikdy nespúšťať“, WI 239) — zisťuje sa IBA prítomnosť (IS NOT NULL) počtom, hodnoty sa nikdy nečítajú do reportu",
        ),
    ] {
        if let Some(n) = count_not_null(conn, table, column) {
            p.never_executed_counts.push((key, n));
            if n > 0 {
                p.warnings.push(format!(
                    "foreign_regex_requires_decision: {key} — {n} výskytov (IS NOT NULL); regex z cudzieho súboru sa NIKDY nekompiluje ani nevyhodnocuje (žiadny Regex::new/RegexSet) — použitie vyžaduje rozhodnutie o licencia-gate. Report obsahuje iba tento počet — hodnoty sa nevypisujú ani nehášujú ({ref_doslovne})"
                ));
            }
        }
    }

    p.import_map_rows = p.map_records.len();
    p
}

// ---------------------------------------------------------------------------
// Interná infraštruktúra čítania
// ---------------------------------------------------------------------------

/// Existuje → `Vec` riadkov `SELECT * FROM <table>`; chýbajúca tabuľka →
/// varovanie a `None` (staršie verzie majú menej tabuliek, doc 1019 §2).
/// Prvý stĺpec je ID (doc 1019 §3: všetky zoznamové tabuľky majú ID ako
/// prvý stĺpec). Iba `SELECT` — zápis nie je súčasťou tohto modulu.
fn rows_of(
    conn: &rusqlite::Connection,
    table: &'static str,
    p: &mut MmbPreview,
) -> Option<Vec<RowView>> {
    let Ok(mut stmt) = conn.prepare(&format!("SELECT * FROM {table}")) else {
        p.warnings.push(format!(
            "table_missing: {table} v zdroji neexistuje (staršia verzia? doc 1019 §2) — mapujem 0 riadkov"
        ));
        return None;
    };
    // rusqlite 0.41: `column_names()` je iterátor, nie Vec
    let cols: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    // počet stĺpcov zo `Statement` pred `query_map` (WI 217: E0599 na
    // rusqlite 0.41 — `Row` ho nemá)
    let ncols = stmt.column_count();
    let rows = stmt.query_map([], move |row| {
        let mut vals = Vec::with_capacity(ncols);
        for i in 0..ncols {
            vals.push(row.get::<_, SqlValue>(i).unwrap_or(SqlValue::Null));
        }
        Ok(vals)
    });
    let vals = match rows {
        Ok(rows) => rows.flatten().collect::<Vec<Vec<SqlValue>>>(),
        Err(_) => Vec::new(),
    };
    Some(
        vals.into_iter()
            .map(|vals| RowView {
                cols: cols.clone(),
                vals,
            })
            .collect(),
    )
}

/// WI 235: POČET riadkov bez prečítania hocijakého obsahu —
/// `SELECT COUNT(*)`. Pre tabuľky, ktoré zámerne neimportujeme
/// (`SETTING_V1`, `USAGE_V1`, defenzívne `ACCESSINFO_V1`), je to jediná
/// dotazovacia forma: report nesmie vidieť hodnoty riadkov (doc 1019 §3.1
/// „často heslá!“), takže `SELECT *` tu prichádza v úvahu ani omylom.
/// `None` = tabuľka v zdroji neexistuje (prázdny zdroj → `Some(0)`).
fn count_rows(conn: &rusqlite::Connection, table: &str) -> Option<usize> {
    let mut stmt = conn
        .prepare(&format!("SELECT COUNT(*) FROM {table}"))
        .ok()?;
    stmt.query_row([], |r| r.get::<_, i64>(0))
        .ok()
        .map(|n| n.max(0) as usize)
}

/// WI 239: počet riadkov, kde stĺpec **Nie je NULL** — `SELECT COUNT(*)`
/// s podmienkou `IS NOT NULL` (doslovne podľa karty: „len zisti
/// prítomnosť (`IS NOT NULL`)“). Určené pre cudzie regexy
/// (`PAYEE_V1.PATTERN`, `CUSTOMFIELD_V1.PROPERTIES`): dotaz vráti iba
/// číslo — hodnota sa nedostane do procesu, regex sa **nikdy
/// nekompiluje ani nevyhodnocuje** (licencia-gate blokátor; karta
/// WI 239). `None` = tabuľka ani stĺpec v zdroji neexistuje (staršie
/// verzie majú menej stĺpcov, doc 1019 §2) — chýbajúcu tabuľku už
/// hlási mapovacia sekcia tej ktorej tabuľky (`table_missing`).
/// Názvy tabuľky aj stĺpca sú len interné literály, nie vstup z zdroja.
fn count_not_null(conn: &rusqlite::Connection, table: &str, column: &str) -> Option<usize> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT COUNT(*) FROM {table} WHERE {column} IS NOT NULL"
        ))
        .ok()?;
    stmt.query_row([], |r| r.get::<_, i64>(0))
        .ok()
        .map(|n| n.max(0) as usize)
}

/// Pohľad na riadok: mená stĺpcov + hodnoty (`SqlValue`), schema-tolerantne.
#[derive(Clone)]
pub struct RowView {
    cols: Vec<String>,
    vals: Vec<SqlValue>,
}

/// SQLite identifikátor: meno obalené v dvojitých úvodzovkách, vnútorná `"`
/// zdvojená. Názvy tabuliek tohto modulu sú interné literály volajúceho
/// (NIE vstup zo zdroja), a názvy stĺpcov pochádzajú z `PRAGMA table_info` —
/// obe idú cez quoting, aby z nich nikdy nevznikol SQL povrch (WI 242 N4).
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Objaví NÁZOV ID stĺpca tabuľky — NIE tichou domnienkou, že je prvý
/// (karta WI 242 N4). Pravidlá v tomto poradí, každé menovité:
/// 1. stĺpec s menom presne `<TABLE>_ID` (veľkosť písmen tolerantne),
/// 2. stĺpec deklarovaný ako `PRIMARY KEY` (`PRAGMA table_info.pk != 0`, pri
///    viacerých ten s najmenším `cid`) — MMEX deklaruje ID stĺpec ako
///    `INTEGER PRIMARY KEY` (doc 1019 §3); hovorí to schéma sama, nie naša
///    domnienka o poradí stĺpcov,
/// 3. najkratšie stĺpcové meno končiace na `_ID` (veľkosť písmen tolerantne),
///    pri rovnakej dĺžke prvé v poradí schémy,
/// 4. prvý stĺpec — posledná záchrana, tu zdokumentovaná (nie tichá).
///
/// Pravidlo 2 MUSÍ ísť PRED pravidlom 3: v MMEX schéme je najkratšie meno
/// končiace na `ID` často cudzí kľúč — `SUBCATEGORY_V1` má `CATEGID` kratšie
/// ako `SUBCATID`/`SUBCATEGID` a `BUDGETSPLITTRANSACTIONS_V1` má `TRANSID`
/// kratšie ako `SPLITTRANSID`. Vybrať taký stĺpec by znamenalo overovať
/// referenciu proti nesprávnej množine ID, čo je tichá chyba horšia než tá,
/// ktorú N4 rieši.
///
/// `None` = tabuľka v zdroji neexistuje (`PRAGMA table_info` vracia nula
/// riadkov) — rovnaká semantika ako predtým.
fn discover_id_column(conn: &rusqlite::Connection, table: &str) -> Option<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({})", quote_ident(table)))
        .ok()?;
    // PRAGMA table_info: (cid, name, type, notnull, dflt_value, pk)
    let cols: Vec<(i64, String, i64)> = stmt
        .query_map([], |row| {
            let cid = row.get::<_, i64>(0).unwrap_or(0);
            let name = row
                .get::<_, Option<String>>(1)
                .ok()
                .flatten()
                .unwrap_or_default();
            let pk = row.get::<_, Option<i64>>(5).ok().flatten().unwrap_or(0);
            Ok((cid, name, pk))
        })
        .ok()?
        .flatten()
        .collect();
    if cols.is_empty() {
        return None;
    }
    let exact = format!("{table}_ID");
    if let Some((_, name, _)) = cols.iter().find(|(_, n, _)| n.eq_ignore_ascii_case(&exact)) {
        return Some(name.clone());
    }
    if let Some((_, name, _)) = cols
        .iter()
        .filter(|(_, _, pk)| *pk != 0)
        .min_by_key(|(cid, _, _)| *cid)
    {
        return Some(name.clone());
    }
    if let Some((_, name, _)) = cols
        .iter()
        .filter(|(_, n, _)| n.to_ascii_uppercase().ends_with("_ID"))
        .min_by_key(|(cid, n, _)| (n.len(), *cid))
    {
        return Some(name.clone());
    }
    cols.iter()
        .min_by_key(|(cid, _, _)| *cid)
        .map(|(_, n, _)| n.clone())
}

/// **WI 526 (KROK 3):** NÁZOV ID stĺpca tabuľky zdroja pre množinové čítanie
/// (`id_set_silent`; `name_map_silent` má mená stĺpcov už v ruke, preto
/// volá `id_column_from_cols` s tou istou voľbou) — PORADIE, nie výmena:
/// 1. kandidát z `MMEX_ID_COLUMN_CANDIDATES` (cez `row_id_idx`) — tí istí
///    kandidáti, z ktorých číta per riadok `row_id_of` (WI 521),
/// 2. len ak schéma zdroja neobsahuje žiadneho kandidáta tej tabuľky,
///    objavovacie pravidlá 1..4 funkcie `discover_id_column` (WI 242 N4).
///
/// Pred kartou mal modul dve definície tej istej hodnoty: riadok sa čítal z
/// kandidátskych mien, množina ID tej istej entity pravidlami 1..4, ktorých
/// pravidlo 4 („prvý stĺpec“) je pozícia. Šesť tabuliek čítal náhľad oboma
/// cestami naraz (`ACCOUNTLIST_V1`, `CATEGORY_V1`, `SUBCATEGORY_V1`,
/// `PAYEE_V1`, `BILLSDEPOSITS_V1`, `BUDGETSPLITTRANSACTIONS_V1` — merané na
/// `main` `a198874`) a pri prehadnutej schéme sa títo dvaja čitatelia téhož
/// riadku nezhodli. Rozhodnutie #6017 znie: ID riadku sa číta z MENA a bez
/// fallbacku na pozíciu. Pre tieto šesť tabuľky o tom rozhoduje kandidát:
/// merané na 9 tracknutých `.mmb`, každá z nich má v každej fixtúre, kde
/// tabuľka existuje, kandidátsky ID stĺpec ako prvý stĺpec a deklarovaný PK,
/// takže pravidlo 4 sa k nim nikdy nedostane — a per-riadkové `row_id_of`
/// žiadny fallback nemá vôbec.
///
/// `discover_id_column` preto mazať nemožno: je to jediná cesta, ako overiť
/// referenciu v zdroji, kde sa ID stĺpec menuje inak než kandidát
/// (`ACCOUNTLIST_V1_ID`, `PAYEE_ID`). Pinujú to cudzie testy WI 242 N4
/// `id_set_silent_objavi_id_stlca_presne_table_id` a
/// `id_set_silent_bez_deklarovaneho_kluca_hlada_meno_konciace_id` — bez
/// fallbacku by `id_set_silent` nad takouto tabuľkou vrátil `None`,
/// overovanie referencií by prestalo mlčať a platná referencia by sa nedala
/// rozlíšiť od prasknutej.
///
/// `None` = tabuľka v zdroji neexistuje.
fn source_id_column(conn: &rusqlite::Connection, table: &str) -> Option<String> {
    let cols = table_columns(conn, table)?;
    id_column_from_cols(conn, table, &cols)
}

/// Tá istá voľba ID stĺpca, len pre volajúceho, ktorý už mená stĺpcov má:
/// kandidát z `MMEX_ID_COLUMN_CANDIDATES` (cez `row_id_idx`), a len keď
/// schéma zdroja neobsahuje žiadneho kandidáta, objavovacie pravidlá 1..4
/// (`discover_id_column`, WI 242 N4). Jedno miesto, jedna definícia —
/// volá ju `source_id_column` aj `name_map_silent`.
fn id_column_from_cols(
    conn: &rusqlite::Connection,
    table: &str,
    cols: &[String],
) -> Option<String> {
    if let Some(idx) = row_id_idx(cols, table) {
        return Some(cols[idx].clone());
    }
    discover_id_column(conn, table)
}

/// Názvy stĺpcov tabuľky zdroja (`None` = tabuľka neexistuje). WI 241:
/// zisťovanie `PARENTID` v `CATEGORY_V1` je schema-tolerantné a bez
/// domnienky; `LIMIT 0` nečíta žiadne bunky — iba hlavičku výsledku.
fn table_columns(conn: &rusqlite::Connection, table: &str) -> Option<Vec<String>> {
    let stmt = conn
        .prepare(&format!("SELECT * FROM {table} LIMIT 0"))
        .ok()?;
    // rusqlite 0.41: `column_names()` je iterátor (0.41.1: `&self`)
    let cols: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    Some(cols)
}

/// ID stĺpca tabuľky ako množina, **bez varovania** — varovanie o
/// chýbajúcej tabuľke patrí mapovacej sekcii tej ktorej tabuľky (inak by
/// sa opakovalo). `None` = tabuľka neexistuje (WI 232: kontrola CATEGID
/// splitov pred sekciou kategórií). Iba `SELECT`.
///
/// ID stĺpec NEJE tichá domnienka „prvý stĺpec“ — menom ho odpovedá
/// `source_id_column` (WI 526): najprv tí istí kandidáti, z ktorých číta
/// ten istý riadok `row_id_of`, a len keď kandidát v schéme zdroja nie je,
/// objavovacie pravidlá 1..4 (WI 242 N4). `None` nastane, keď tabuľka v
/// zdroji neexistuje; to neznamená „referencia väzí“, ale „overenie nie je
/// možné“.
fn id_set_silent(conn: &rusqlite::Connection, table: &str) -> Option<HashSet<i64>> {
    let id_col = source_id_column(conn, table)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {} FROM {}",
            quote_ident(&id_col),
            quote_ident(table)
        ))
        .ok()?;
    let rows = stmt
        .query_map([], |row| {
            let v: SqlValue = row.get::<_, SqlValue>(0).unwrap_or(SqlValue::Null);
            Ok(match v {
                SqlValue::Integer(n) => Some(n),
                SqlValue::Text(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            })
        })
        .ok()?;
    let mut set = HashSet::new();
    for v in rows.flatten().flatten() {
        set.insert(v);
    }
    Some(set)
}

fn col_idx(row: &RowView, name: &str) -> Option<usize> {
    row.cols.iter().position(|c| c.eq_ignore_ascii_case(name))
}

// ---------------------------------------------------------------------------
// WI 516 (rozhodnutie riaditeľa #6017, varianta A): JEDNO čítanie ID
// transakcie riadku `CHECKINGACCOUNT_V1`.
//
// Pred opravou čítali tú istú hodnotu dvoma spôsobmi: náhľad po **pozícii**
// 0 (`cell_i64(&row, 0)`), plán podľa **mena** stĺpca (`pick_col` +
// `rr.i64v`). Pri schéme s `TRANSID` inde než prvým stĺpcom to dalo dvom
// stranám rôzne ID — náhľad potom pripájal iné splity, než plán zapisoval.
//
// Domov tohto pravidla je tento modul, nie `finance::mmex_import`:
// * pravidlo je o **zdroji** (`.mmb` schéma), a celý slovník čítania zdroja
//   (`rows_of`, `RowView`, `col_idx`, `source_id_column`, koercia bunky)
//   žije tu;
// * smer závislosti je už dnes `mmex_import` → `finance_mmex_map`
//   (`preview_mmb`, `SplitPreview`, `to_minor_units`); obrátená hrana by
//   náhľad závisle naviazala na plánovač zápisu;
//   `finance_mmex.rs` (vrstva prístupu k súboru) nepozná ani jeden názov
//   stĺpca — merané: 0 výskytov `TRANSID`/`col_idx`/`table_info` v tom
//   súbore — takže tam pravidlo nepatrí;
// * D-135 už rozhodol, že riadky zdroja sa čítajú na jednom mieste
//   (plán číta splity z náhľadu) — ID transakcie je ten istý prípad.
// ---------------------------------------------------------------------------

/// Názov stĺpca, ktorý v `CHECKINGACCOUNT_V1` nesie ID transakcie.
pub const MMEX_TXN_ID_COLUMN: &str = "TRANSID";

/// Menovitá chyba čítania ID transakcie (WI 516). Jedno meno, jedna
/// pravda: *tento riadok nemá ID transakcie* — príčina (stĺpec chýba,
/// alebo bunka nie je čitateľná) patrí do detailu, nie do druhého kódu.
/// `mmex_unreadable` sa tu nepoužíva: v `mmex_import.rs` nesie dve pravdy
/// (SQL zlyhal **aj** stĺpec chýba, ~40 volaní) a v náhľade vôbec nie je.
pub const MMEX_TXN_ID_MISSING: &str = "mmex_txn_id_missing";

/// Dôvod, prečo riadok nemá ID transakcie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnIdError {
    /// tabuľka nemá stĺpec `TRANSID` vôbec
    ColumnMissing,
    /// stĺpec je, ale bunka riadku nie je čitateľná ako i64
    CellMissing,
}

impl TxnIdError {
    /// Kód pre report obech strán (náhľad `MapRowError`, plán
    /// `ImportError`) — tá istá pravda má tá istý menovitý kód.
    pub fn code(&self) -> &'static str {
        MMEX_TXN_ID_MISSING
    }
    /// Veta do detailu; hovorí len to, čo skutočne zistila.
    pub fn reason(&self) -> &'static str {
        match self {
            TxnIdError::ColumnMissing => "CHECKINGACCOUNT_V1 nemá stĺpec TRANSID",
            TxnIdError::CellMissing => {
                "bunka TRANSID nie je čitateľná ako i64 (NULL, Blob alebo text mimo rozsahu)"
            }
        }
    }
}

/// Prístup k bunkám zdroja po indexe. Náhľad prenáša riadok ako `RowView`,
/// plán ako `rusqlite::Row` + `RowReader` — vďaka tomu obe strany volajú
/// tú istú funkciu a nie dve kópie toho istého pravidla.
pub trait SourceCells {
    fn source_cols(&self) -> &[String];
    fn source_cell(&self, idx: usize) -> SqlValue;
}

impl SourceCells for RowView {
    fn source_cols(&self) -> &[String] {
        &self.cols
    }
    fn source_cell(&self, idx: usize) -> SqlValue {
        self.vals.get(idx).cloned().unwrap_or(SqlValue::Null)
    }
}

/// Index stĺpca ID transakcie podľa MENA — jediné miesto, ktoré pravidlo
/// pozná (veľkosť písmen tolerantne, ako všade pri zdrojových stĺpcoch).
fn txn_id_idx(cols: &[String]) -> Option<usize> {
    cols.iter()
        .position(|c| c.eq_ignore_ascii_case(MMEX_TXN_ID_COLUMN))
}

/// Názov stĺpca ID transakcie; plán ho potrebuje aj pre `ORDER BY`, a to
/// z tej istej definície pravidla, nie z lokálnej kópie.
pub fn txn_id_column(cols: &[String]) -> Option<&str> {
    txn_id_idx(cols).map(|i| cols[i].as_str())
}

/// **Jediné čítanie ID transakcie z riadku `CHECKINGACCOUNT_V1`** — volá
/// ho náhľad aj plán. Žiadny fallback na pozíciu: chýbajúce ID je
/// menovitá chyba, nie tiché preskočenie riadka.
pub fn txn_id_of<R: SourceCells + ?Sized>(row: &R) -> Result<i64, TxnIdError> {
    let idx = txn_id_idx(row.source_cols()).ok_or(TxnIdError::ColumnMissing)?;
    i64_from_cell(&row.source_cell(idx)).ok_or(TxnIdError::CellMissing)
}

// ---------------------------------------------------------------------------
// WI 521 (rozhodnutie riaditeľa #6017, KROK 2): JEDNO čítanie ID riadku
// pre KAŽDÚ mapovanú MMEX tabuľku — z MENA jej ID stĺpca.
//
// WI 516 zjednotil ID transakcie (`CHECKINGACCOUNT_V1.TRANSID`). KROK 2
// zjednocuje zvyšných 10 náhľadových miest, ktoré čítali ID riadku po
// POZÍCII 0, zatiaľ čo plán čítal ten istý riadok podľa MENA. Merané na
// `main` `7e7b61f0`: 22 náhľadových volaní `cell_i64(&row, 0)` — 10 z nich
// rieši táto karta, 12 má len jedno čítanie (druhý čítač neexistuje) a
// ostáva v baseline stráže
// `wi521_straz_nahlad_necita_id_mmex_riadku_po_pozicii`.
//
// Prečo to nie je kozmetika: `cell_i64(&row, 0)` predpokladá, že ID stĺpec
// je prvý stĺpec schémy. Plán tento predpoklad nemá. Pri zdroji, kde prvý
// stĺpec ID nie je, náhľad čítal cudzie číslo a plán to pravé — dve strany
// s rôznym ID tej istej entity. Najdrahší prípad je `CURRENCYFORMATS_V1`:
// mapa mieriek (`scales_by_id` → `account_decimals`) je kľúčovaná ID meny,
// takže zle prečítané ID dá náhľadu sumy v ZLÝCH minor units, nie chybu.
// Pinované číslom v `tests/finance_wi521_mmex_id_read_unify.rs`.
//
// Kandidátske mená preberáme DOSLOVNE zo zoznamov, ktoré mal plán na maine
// (merané: `pick_col(&cols, &[...])` pri každej tabuľke), takže karta
// nemení pravidlo výberu mena — len ho robí spoločným. `CHECKINGACCOUNT_V1`
// tu nie je: jeho `TRANSID` nemá tvar `<TABLE>_ID` a má vlastné, už
// zjednotené pravidlo (`txn_id_of`, WI 516).
// ---------------------------------------------------------------------------

/// Názvy ID stĺpca mapovaných MMEX tabuliek — jediná tabuľka pravdy, čítajú
/// ju všetky strany: náhľad per riadok (`row_id_of`), plán (`mmex_id_column`)
/// a od WI 526 aj množinové čítania toho istého modulu (`id_set_silent` cez
/// `source_id_column`, `name_map_silent` cez `id_column_from_cols`), ktoré
/// pýtajú kandidátov ako prvých a objavovacie pravidlá (WI 242 N4) len keď
/// kandidát v schéme nie je. Kandidáti sú v poradí, v ktorom ich hľadal plán
/// (merané na `main`).
pub const MMEX_ID_COLUMN_CANDIDATES: &[(&str, &[&str])] = &[
    ("ACCOUNTLIST_V1", &["ACCOUNTID"]),
    ("BILLSDEPOSITS_V1", &["BDID"]),
    ("BUDGETSPLITTRANSACTIONS_V1", &["SPLITTRANSID"]),
    ("BUDGETTABLE_V1", &["BUDGETENTRYID"]),
    ("BUDGETYEAR_V1", &["BUDGETYEARID"]),
    ("CATEGORY_V1", &["CATEGORYID", "CATEGID"]),
    ("CURRENCYFORMATS_V1", &["CURRENCYID"]),
    ("PAYEE_V1", &["PAYEEID"]),
    ("SUBCATEGORY_V1", &["SUBCATEGID", "SUBCATID", "SUBID"]),
    ("TAG_V1", &["TAGID"]),
    ("TAGLINK_V1", &["TAGLINKID"]),
];

/// Menovitá chyba čítania ID riadku (WI 521). Tá istá pravda má tá istý
/// kód na oboch stranách — náhľad `MapRowError`, plán `ImportError`.
pub const MMEX_ROW_ID_MISSING: &str = "mmex_row_id_missing";

/// Dôvod, prečo riadok nemá čitateľné ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowIdError {
    /// tabuľka nemá žiadny z kandidátskych názvov ID stĺpca
    ColumnMissing,
    /// stĺpec je, ale bunka riadku nie je čitateľná ako i64
    CellMissing,
}

impl RowIdError {
    pub fn code(&self) -> &'static str {
        MMEX_ROW_ID_MISSING
    }
    /// Veta do detailu; hovorí len to, čo skutočne zistila — tabuľku,
    /// kandidátske mená a čo sa nepodarilo.
    pub fn reason(&self, table: &str) -> String {
        let cands = mmex_id_candidates(table)
            .map(|c| c.join(" / "))
            .unwrap_or_else(|| "tabuľka nie je v MMEX_ID_COLUMN_CANDIDATES".to_string());
        match self {
            RowIdError::ColumnMissing => {
                format!("{table} nemá žiadny z kandidátskych ID stĺpcov [{cands}]")
            }
            RowIdError::CellMissing => format!(
                "{table}: bunka ID stĺpca [{cands}] nie je čitateľná ako i64 \
                 (NULL, Blob alebo text mimo rozsahu)"
            ),
        }
    }
}

/// Kandidátske názvy ID stĺpca tabuľky (`None` = tabuľka nie je v
/// `MMEX_ID_COLUMN_CANDIDATES`).
pub fn mmex_id_candidates(table: &str) -> Option<&'static [&'static str]> {
    MMEX_ID_COLUMN_CANDIDATES
        .iter()
        .find(|(t, _)| *t == table)
        .map(|(_, c)| *c)
}

/// Index ID stĺpca podľa MENA — jediné miesto, ktoré pozná kandidátov.
fn row_id_idx(cols: &[String], table: &str) -> Option<usize> {
    let cands = mmex_id_candidates(table)?;
    cands
        .iter()
        .find_map(|c| cols.iter().position(|n| n.eq_ignore_ascii_case(c)))
}

/// Názov ID stĺpca tabuľky; plán ho potrebuje aj pre `ORDER BY` — z tej
/// istej definície, nie z lokálnej kópie `pick_col`.
pub fn mmex_id_column<'a>(cols: &'a [String], table: &str) -> Option<&'a str> {
    row_id_idx(cols, table).map(|i| cols[i].as_str())
}

/// **Jediné čítanie ID riadku mapovanej MMEX tabuľky** — volá ho náhľad aj
/// plán. Žiadny fallback na pozíciu (WI 521, rozhodnutie #6017).
pub fn row_id_of<R: SourceCells + ?Sized>(row: &R, table: &str) -> Result<i64, RowIdError> {
    let idx = row_id_idx(row.source_cols(), table).ok_or(RowIdError::ColumnMissing)?;
    i64_from_cell(&row.source_cell(idx)).ok_or(RowIdError::CellMissing)
}

/// Oznamovací kostra rovnaká ako WI 516: chýbajúci **stĺpec** je pravda o
/// tabuľke (hlási sa RAZ, nie toľkokrát koľko je riadkov), chýbajúca
/// **bunka** je pravda o riadku (hlási sa per riadok). `source_id: 0` =
/// ID riadka nepoznáme — MMEX ID sú >= 1, takže 0 nikoho nemätie.
fn report_row_id_error(
    p: &mut MmbPreview,
    table: &'static str,
    err: RowIdError,
    column_reported: &mut bool,
    row_no: usize,
) {
    if err == RowIdError::ColumnMissing {
        if *column_reported {
            return;
        }
        *column_reported = true;
        p.errors.push(MapRowError {
            source_table: table,
            source_id: 0,
            code: err.code(),
            detail: format!(
                "{} — žiadny riadok sa nemapuje; fallback na pozíciu 0 je zakázaný (WI 521)",
                err.reason(table)
            ),
        });
    } else {
        p.errors.push(MapRowError {
            source_table: table,
            source_id: 0,
            code: err.code(),
            detail: format!(
                "riadok #{row_no} {table}: {} — riadok sa nemapuje (WI 521)",
                err.reason(table)
            ),
        });
    }
}

/// **WI 256:** mapa `id → názov` pre kategóriové tabuľky — iba `SELECT`,
/// **bez varovania** (varovanie o chýbajúcej tabuľke patrí mapovacej
/// sekcii tej ktorej tabuľky, rovnaká konvencia ako `id_set_silent`
/// WI 232). Chýbajúca tabuľka alebo chýbajúci stĺpec názvu = prázdna
/// mapa (schema-tolerantné, doc 1019 §2). Názvy slúžia len na
/// `category_name` v `splits_preview` — nikdy na výber, zovšeobecnenie
/// ani porovnanie.
fn name_map_silent(
    conn: &rusqlite::Connection,
    table: &str,
    name_col: &str,
) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    // WI 526: mená stĺpcov zdroja sa čítajú RAZ a ID stĺpec vyberá
    // `id_column_from_cols` — tí istí kandidáti ako per-riadkové `row_id_of`,
    // objavovacie pravidlá (WI 242 N4) len keď schéma zdroja neobsahuje
    // žiadneho kandidáta.
    let Some(cols) = table_columns(conn, table) else {
        return map;
    };
    let Some(id_col) = id_column_from_cols(conn, table, &cols) else {
        return map;
    };
    // stĺpec s názvom nemusí existovať (schema zdroja rozhoduje). Meno
    // MUSÍ byť overené cez `table_columns`, NIE len pripravené v SELECT:
    // SQLite vykladá neznámy double-quoted identifikátor ako REŤAZCOVÝ
    // LITERÁL (compatibility mienka), a mapa by dostala fiktívny „názov“
    // stĺpca ako hodnotu — presne ten fiktívny výstup, ktorému D-104
    // bráni. Chýbajúci stĺpec → prázdna mapa, nie domnienka.
    let Some(actual_name) = cols.iter().find(|c| c.eq_ignore_ascii_case(name_col)) else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT {}, {} FROM {}",
        quote_ident(&id_col),
        quote_ident(actual_name),
        quote_ident(table)
    )) else {
        return map;
    };
    let rows = stmt.query_map([], |row| {
        let id: SqlValue = row.get::<_, SqlValue>(0).unwrap_or(SqlValue::Null);
        let name: SqlValue = row.get::<_, SqlValue>(1).unwrap_or(SqlValue::Null);
        Ok((
            match id {
                SqlValue::Integer(n) => Some(n),
                SqlValue::Text(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            },
            match name {
                SqlValue::Text(s) => Some(s),
                SqlValue::Integer(n) => Some(n.to_string()),
                _ => None,
            },
        ))
    });
    if let Ok(rows) = rows {
        for (id, name) in rows.flatten() {
            if let (Some(i), Some(n)) = (id, name) {
                map.insert(i, n);
            }
        }
    }
    map
}

/// **WI 256:** vyrieši názov kategórie splitu podľa tvaru kategóriového
/// modelu zdroja (`category_model_shape` WI 241 — tvar už rozpoznala
/// sekcia, tu sa len skúšia obe tabuľky): `SUBCATEGID` (≠ `-1`) najprv
/// v `SUBCATEGORY_V1` (starý model), potom v `CATEGORY_V1` (nový model
/// 1.8+ drží podkategórie v tej istej tabuľke); inak `CATEGID`/
/// `CATEGORYID` v `CATEGORY_V1`. `None` = ner resolvoiteľný — surové ID
/// ostáva v položke (D-135, nikdy tiché zahodenie).
fn resolve_split_category_name(
    category_id: Option<i64>,
    subcategory_id: Option<i64>,
    cat_names: &HashMap<i64, String>,
    subcat_names: &HashMap<i64, String>,
) -> Option<String> {
    if let Some(s) = subcategory_id {
        if s != -1 {
            if let Some(n) = subcat_names.get(&s) {
                return Some(n.clone());
            }
            if let Some(n) = cat_names.get(&s) {
                return Some(n.clone());
            }
        }
    }
    let c = category_id?;
    if c == -1 {
        return None;
    }
    cat_names.get(&c).cloned()
}

fn cell_text(row: &RowView, idx: usize) -> Option<String> {
    match row.vals.get(idx)? {
        SqlValue::Text(s) => Some(s.clone()),
        SqlValue::Integer(n) => Some(n.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        SqlValue::Null | SqlValue::Blob(_) => None,
    }
}

/// WI 248: bunka JE prítomná (nie NULL) — kontrola neúplnej nohy
/// (`TOAMOUNT` bez `TOACCOUNTID` a naopak); NULL = nevyplnené, nie suma 0.
fn cell_present(row: &RowView, idx: usize) -> bool {
    !matches!(row.vals.get(idx), Some(SqlValue::Null) | None)
}

/// **WI 516:** jediná koercia bunky zdroja na `i64`. `cell_i64` je len jej
/// pohľad na `RowView`; plán (`finance::mmex_import`) číta tou istou
/// funkciou, takže tá istá bunka `TRANSID` má v náhľade aj pláne tú istú
/// semantiku (D-37 — jedno pravidlo na jednom mieste).
fn i64_from_cell(v: &SqlValue) -> Option<i64> {
    match v {
        SqlValue::Integer(n) => Some(*n),
        SqlValue::Text(s) => s.trim().parse::<i64>().ok(),
        SqlValue::Real(f) => round_half_away_from_zero(*f),
        SqlValue::Null | SqlValue::Blob(_) => None,
    }
}

fn cell_i64(row: &RowView, idx: usize) -> Option<i64> {
    row.vals.get(idx).and_then(i64_from_cell)
}

fn cell_f64(row: &RowView, idx: usize) -> Option<f64> {
    match row.vals.get(idx)? {
        SqlValue::Real(f) => Some(*f),
        SqlValue::Integer(n) => Some(*n as f64),
        SqlValue::Text(s) => s.trim().parse::<f64>().ok(),
        SqlValue::Null | SqlValue::Blob(_) => None,
    }
}

/// Mena zo zdroja: `SCALE` → desatinné miesta (None = neplatný SCALE;
/// riadky okolo nej musia zlyhať menovito, nie ticho). `CURRENCY_SYMBOL`
/// sa tu neuchováva — číta sa len pre varovanie o chýbajúcom ISO kóde.
struct Currency {
    decimals: Option<u32>,
}

/// WI 249: maximálny akceptovateľný počet desatinných miest (`SCALE`
/// mocnina desiatky). Mierka > 18 miest je mimo rozsahu i64 minor units
/// (i64::MAX má 19 platných číslic) → menovitý `mmex_bad_scale`, nikdy
/// tichá domnienka.
const MAX_SCALE_DECIMALS: u32 = 18;

/// Mená stĺpcov oddelovačov: doc 1019 §3.7 uvádza `DECIMAL_POINT` /
/// `GROUP_SEPARATOR`, karta WI 249 mená `DECIMALPOINT` /
/// `DECIMALSEPARATOR` / `GROUPSEPARATOR` (⚠). Čítačka skúša obe spellings
/// — tretiu nevymýšľa (D-104, schéma z docu).
const DECIMAL_SEP_COLS: [&str; 3] = ["DECIMAL_POINT", "DECIMALPOINT", "DECIMALSEPARATOR"];
const GROUP_SEP_COLS: [&str; 2] = ["GROUP_SEPARATOR", "GROUPSEPARATOR"];

/// Mena zo zdroja — WI 249: DVE FAZY (zbrať, potom rozhodnúť). Nikdy
/// tichý výber prvého/posledného riadka:
/// - rovnaké `CURRENCYNAME` pri rôznych `CURRENCYID` → `currency_name_ambiguous`
///   (náhľad menu podľa mena nikdy nevyberá; každé ID si necháva svoju mierku);
/// - ten istý `CURRENCYID` s rôznym `SCALE` → `currency_scale_conflict`
///   s oboma hodnotami a mierka pre ID sa neurčí (ani prvý, ani posledný);
/// - oddelovače sa len HLÁSIA (`currency_separators_nonstandard`), nikdy
///   neprepisujú čísla — čiastky idú z numerickej hodnoty cez mierku;
/// - `SCALE` mimo rozsahu (záporný, > 18 miest, nie mocnina 10) →
///   `mmex_bad_scale`; CHÝBAJÚCI stĺpec `SCALE` → `mmex_currency_missing`.
///
/// Vracia `BTreeMap` (WI 527): volanie iteruje cez menu a poradie iterácie
/// uniká do výstupu — `map_records` aj per-cieľové `proposed_target_id`,
/// ktoré `propose` prideľuje v poradí volaní. `HashMap` má RandomState
/// náhodný per inštancia, takže aj dva behy téhož kódu sa líšili; `BTreeMap`
/// iteruje vzostupne podľa `CURRENCYID` a výstup je deterministický.
fn read_currencies(conn: &rusqlite::Connection, p: &mut MmbPreview) -> BTreeMap<i64, Currency> {
    let mut out = BTreeMap::new();
    let Some(rows) = rows_of(conn, "CURRENCYFORMATS_V1", p) else {
        p.warnings.push(
            "currencies_missing: CURRENCYFORMATS_V1 chýba — žiadna mierka nie je zistená; všetky peniažné riadky zlyhajú menovito (WI 222: tiché 2 zakázané)".to_string(),
        );
        return out;
    };

    struct CurRow {
        id: i64,
        name: Option<String>,
        scale: Option<i64>,
        symbol: String,
        dec_sep: Option<String>,
        grp_sep: Option<String>,
    }
    // stĺpec SCALE: ak v zdroji CHÝBA, je to mmex_currency_missing (karta f),
    // nie mmex_bad_scale (neplatná hodnota).
    let scale_col = rows.first().and_then(|r| col_idx(r, "SCALE"));
    // oddelovače: karta WI 249 aj doc 1019 majú rôzne spellings a zdroj môže
    // mať OBOJE naraz → per-riadok berieme prvú NEPRÁZDNU hodnotu z
    // kandidátskych stĺpcov (v poradí kandidátov), nič nevymýšľame.
    let dec_cols: Vec<usize> = DECIMAL_SEP_COLS
        .iter()
        .filter_map(|n| rows.first().and_then(|r| col_idx(r, n)))
        .collect();
    let grp_cols: Vec<usize> = GROUP_SEP_COLS
        .iter()
        .filter_map(|n| rows.first().and_then(|r| col_idx(r, n)))
        .collect();

    let mut cur_row_no = 0usize;
    // WI 521: chýbajúci stĺpec ID sa hlási RAZ na tabuľku (WI 516).
    let mut cur_id_col = false;
    // --- fáza 1: zebrať riadky v poradí, nič nerozhodovať -------------
    let mut collected: Vec<CurRow> = Vec::with_capacity(rows.len());
    for row in rows {
        cur_row_no += 1;
        let id = match row_id_of(&row, "CURRENCYFORMATS_V1") {
            Ok(v) => v,
            Err(e) => {
                report_row_id_error(p, "CURRENCYFORMATS_V1", e, &mut cur_id_col, cur_row_no);
                continue;
            }
        };
        let nonempty = |cols: &[usize]| -> Option<String> {
            cols.iter().find_map(|i| {
                cell_text(&row, *i)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
        };
        collected.push(CurRow {
            id,
            name: col_idx(&row, "CURRENCYNAME").and_then(|i| cell_text(&row, i)),
            scale: scale_col.and_then(|i| cell_i64(&row, i)),
            symbol: col_idx(&row, "CURRENCY_SYMBOL")
                .and_then(|i| cell_text(&row, i))
                .unwrap_or_default(),
            dec_sep: nonempty(&dec_cols),
            grp_sep: nonempty(&grp_cols),
        });
    }

    // --- fáza 2a: kolízie SCALE v rámci jedného CURRENCYID (karta b) --
    // WI 527: `BTreeMap`, nie `HashMap` — iterácia nižšie (výpis conflict
    // errors) uniká do poradia `p.errors`, a to musí byť deterministické
    // medzi behmi téhož kódu.
    let mut scales_by_id: BTreeMap<i64, Vec<Option<i64>>> = BTreeMap::new();
    for r in &collected {
        let e = scales_by_id.entry(r.id).or_default();
        if !e.contains(&r.scale) {
            e.push(r.scale);
        }
    }
    let conflict_ids: HashSet<i64> = scales_by_id
        .iter()
        .filter(|(_, s)| s.len() > 1)
        .map(|(id, _)| *id)
        .collect();
    for (id, scales) in &scales_by_id {
        if scales.len() > 1 {
            p.errors.push(MapRowError {
                source_table: "CURRENCYFORMATS_V1",
                source_id: *id,
                code: "currency_scale_conflict",
                detail: format!(
                    "CURRENCYFORMATS_V1 CURRENCYID={id} má viac riadkov s RÔZNYM SCALE ({}); mierku pre toto ID neurčujem — ani prvý, ani posledný riadok sa netichý (karta WI 249; D-35: mierka vždy zo zdroja, inak nič)",
                    scales
                        .iter()
                        .map(|s| format!("SCALE={s:?}"))
                        .collect::<Vec<_>>()
                        .join(" vs ")
                ),
            });
        }
    }

    // --- fáza 2b: kolízie CURRENCYNAME pri rôznych CURRENCYID (karta a) ---
    // náhľad NIKDY nevyberá menu podľa mena; hlási menu + ID + ich SCALE.
    let mut ids_by_name: Vec<(String, Vec<i64>)> = Vec::new();
    for r in &collected {
        let Some(nm) = r.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let entry = ids_by_name.iter_mut().find(|(n, _)| n == nm);
        match entry {
            Some((_, ids)) => {
                if !ids.contains(&r.id) {
                    ids.push(r.id);
                }
            }
            None => ids_by_name.push((nm.to_string(), vec![r.id])),
        }
    }
    for (name, ids) in &ids_by_name {
        if ids.len() > 1 {
            let per_id = ids
                .iter()
                .map(|id| {
                    let scales = scales_by_id
                        .get(id)
                        .map(|s| {
                            s.iter()
                                .map(|v| format!("{v:?}"))
                                .collect::<Vec<_>>()
                                .join("/")
                        })
                        .unwrap_or_else(|| "?".to_string());
                    format!("CURRENCYID={id} SCALE={scales}")
                })
                .collect::<Vec<_>>()
                .join(", ");
            p.warnings.push(format!(
                "currency_name_ambiguous: CURRENCYFORMATS_V1 CURRENCYNAME='{name}' je priradené {} rôznym CURRENCYID ({per_id}) — náhľad NIKDY nevyberá menu podľa mena (kolízia by ticho zvolila spätnú mierku, napr. JPY 0 miest vs EUR 2 — D-35); každé ID si necháva svoju mierku (karta WI 249)",
                ids.len()
            ));
        }
    }

    // --- fáza 2c: mierka per ID; kolízny ID ostáva bez mierky ----------
    let mut done: HashSet<i64> = HashSet::new();
    for r in &collected {
        let id = r.id;
        if !done.insert(id) {
            continue;
        }
        let decimals = if conflict_ids.contains(&id) {
            // currency_scale_conflict už bol hlásený — mierka NESMIE byť
            // ticho prvá ani posledná; downstream zlyhá menovito.
            None
        } else if scale_col.is_none() {
            p.errors.push(MapRowError {
                source_table: "CURRENCYFORMATS_V1",
                source_id: id,
                code: "mmex_currency_missing",
                detail: format!(
                    "CURRENCYFORMATS_V1 nemá stĺpec SCALE — mierku pre CURRENCYID={id} neviem určiť zo zdroja; tichá mierka 2 je zakázaná (WI 222; karta WI 249 f: chýbajúci stĺpec SCALE = mmex_currency_missing)"
                ),
            });
            None
        } else {
            let dec = r.scale.and_then(decimals_from_scale);
            if dec.is_none() || dec.is_some_and(|d| d > MAX_SCALE_DECIMALS) {
                p.errors.push(MapRowError {
                    source_table: "CURRENCYFORMATS_V1",
                    source_id: id,
                    code: "mmex_bad_scale",
                    detail: format!(
                        "SCALE {:?} je mimo rozsahu (záporný, nie mocnina desiatky, alebo > {MAX_SCALE_DECIMALS} desatinných miest) — mierku nepoužijem (tichá mierka 2 zakázaná, doc 1019 §3.7; karta WI 249 d)",
                        r.scale
                    ),
                });
                None
            } else {
                dec
            }
        };
        if r.symbol.trim().is_empty() {
            p.warnings.push(format!(
                "currency_missing_iso: CURRENCYFORMATS_V1 id={id} bez CURRENCY_SYMBOL — zhoda podľa ISO kódu (doc 1019 §4) sa nedá vykonať"
            ));
        }
        // WI 249 c: oddelovače sa HLÁSIA menovito, ich hodnota sa NIKDY
        // nepoužije na prepis/preparsovanie čiastok (čiastky idú z
        // numerickej hodnoty cez mierku — decimals_from_scale/to_minor_units).
        let dec_sep = r
            .dec_sep
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ds) = dec_sep {
            if ds != "." {
                let grp = r
                    .grp_sep
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|g| format!(", group={g:?}"))
                    .unwrap_or_default();
                p.warnings.push(format!(
                    "currency_separators_nonstandard: CURRENCYFORMATS_V1 id={id} — desatinný oddelovač je {ds:?} (nie '.') {grp}; hodnota sa NIKDY nepoužije na prepis čiastok, čiastky idú z numerickej hodnoty cez mierku zo zdroja (WI 223; karta WI 249 c)"
                ));
            }
        }
        out.insert(id, Currency { decimals });
    }
    out
}

/// `INFOTABLE_V1` schema-agnosticky (WI 217): dvojice (kľúč, hodnota) z
/// prvej textovej bunky = kľúč, druhej = hodnota; mená stĺpcov doc 1019
/// neuvádza (§3.8 ⚠) — nevymýšľame ich.
///
/// **WI 389 MR1:** `pub(crate)` — write-cesta importu (`mmex_import::
/// build_plan`) číta `BASECURRENCYID` tým istým schema-agnostickým
/// čitateľom (D-37: jedno pravidlo na jednom mieste, druhá kópia heuristiky
/// by sa raz rozšla so stránkou náhľadu).
pub(crate) fn read_infotable(conn: &rusqlite::Connection) -> Vec<(String, String)> {
    let Ok(mut stmt) = conn.prepare("SELECT * FROM INFOTABLE_V1") else {
        return Vec::new();
    };
    let ncols = stmt.column_count();
    let Ok(rows) = stmt.query_map([], move |row| {
        let mut cells: Vec<Option<String>> = Vec::with_capacity(ncols);
        for i in 0..ncols {
            let v: SqlValue = row.get::<_, SqlValue>(i).unwrap_or(SqlValue::Null);
            cells.push(match v {
                SqlValue::Text(s) => Some(s),
                SqlValue::Integer(n) => Some(n.to_string()),
                _ => None,
            });
        }
        Ok(cells)
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cells in rows.flatten() {
        // schema-agnostická heuristika (mená stĺpcov sú doc 1019 §3.8 „⚠
        // overiť“): neprázdne bunky; je prvá celočíselná a sú ich ≥ 3,
        // ide o surrogate ID (scaffold WI 217: rid/key/value) → vynecháme
        // ju. Zvyšok: (kľúč, hodnota).
        let mut nonempty: Vec<String> = cells
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if nonempty.len() >= 3 && nonempty[0].parse::<i64>().is_ok() {
            nonempty.remove(0);
        }
        if nonempty.len() >= 2 {
            out.push((nonempty[0].clone(), nonempty[1].clone()));
        }
    }
    out
}

/// Fingerprint identity zdroja (doc 1019 §4): UID z INFOTABLE (⚠ overiť;
/// schema-agnosticky), inak hash prvých záznamov (účty + transakcie) +
/// názov. SHA-256, hex.
fn fingerprint(file: &MmbFile) -> String {
    let conn = file.connection();
    let info = read_infotable(conn);
    let mut h = Sha256::new();
    if let Some((_, uid)) = info.iter().find(|(k, _)| k.eq_ignore_ascii_case("UID")) {
        h.update(b"uid:");
        h.update(uid.as_bytes());
        return hex(&h.finalize());
    }
    h.update(b"fallback:");
    let name = info
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("USERNAME"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    h.update(name.as_bytes());
    for table in ["ACCOUNTLIST_V1", "CHECKINGACCOUNT_V1"] {
        h.update(b"|");
        h.update(table.as_bytes());
        if let Ok(mut stmt) = conn.prepare(&format!("SELECT * FROM {table} LIMIT 5")) {
            let ncols = stmt.column_count();
            if let Ok(rows) = stmt.query_map([], move |row| {
                let mut cells = Vec::with_capacity(ncols);
                for i in 0..ncols {
                    let v: SqlValue = row.get::<_, SqlValue>(i).unwrap_or(SqlValue::Null);
                    cells.push(match v {
                        SqlValue::Text(s) => s,
                        SqlValue::Integer(n) => n.to_string(),
                        SqlValue::Real(f) => f.to_string(),
                        _ => String::new(),
                    });
                }
                Ok(cells.join("\u{1}"))
            }) {
                for line in rows.flatten() {
                    h.update(b"\n");
                    h.update(line.as_bytes());
                }
            }
        }
    }
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod wi223_date_tests {
    use super::valid_mmex_date;

    // Poznámka N1 (review #2730): tvar sama pustí `2026-13-45`; rozsah musí
    // platit uz v nahľade, inak nahľad ukazuje dátum, ktorý zápis zamietne.
    #[test]
    fn datum_mimo_rozsah_mesiaca_a_dna_zamietame() {
        for s in [
            "2026-13-45",
            "2026-00-10",
            "2026-02-30",
            "2025-02-29",
            "2026-04-31",
            "2026-01-00",
        ] {
            assert!(!valid_mmex_date(s), "malo by byt zamietnuté: {s}");
        }
    }

    #[test]
    fn platne_datumy_vratane_prestupneho_roka_prejdu() {
        for s in [
            "2024-02-29",
            "2026-12-31",
            "2026-01-01",
            "2026-04-30",
            "2000-02-29",
            "2026-06-15T14:30:00",
        ] {
            assert!(valid_mmex_date(s), "malo by byt platné: {s}");
        }
        assert!(!valid_mmex_date("2100-02-29"), "2100 nie je prestupný rok");
    }
}

#[cfg(test)]
mod wi256_preview_tests {
    use super::resolve_split_category_name;
    use std::collections::HashMap;

    fn map(pairs: &[(&str, i64)]) -> HashMap<i64, String> {
        pairs.iter().map(|(n, i)| (*i, (*n).to_string())).collect()
    }

    // WI 256: starý model — SUBCATEGID žije v SUBCATEGORY_V1, názov má
    // prednosť pred názvom rodiča; ID ostáva prítomné aj keď názov nie je.
    #[test]
    fn legacy_subcategid_ma_nazov_z_subcategory_v1() {
        let cats = map(&[("Jedlo", 20)]);
        let subs = map(&[("Diet", 40)]);
        assert_eq!(
            resolve_split_category_name(Some(20), Some(40), &cats, &subs).as_deref(),
            Some("Diet")
        );
        // prasknuté SUBCATEGID: skúsi ešte CATEGORY_V1 (nový model môže
        // mať podkategóriu v tej istej tabuľke), inak None s ID prítomným
        assert_eq!(
            resolve_split_category_name(Some(20), Some(999), &cats, &subs).as_deref(),
            Some("Jedlo")
        );
    }

    // WI 256: nový model — CATEGORYID priamo v CATEGORY_V1; -1 =
    // nevyplnené, NIE dangling → None bez hádania názvu.
    #[test]
    fn new_model_categoryid_z_category_v1_a_minus1_nenastavene() {
        let cats = map(&[("Doprava", 30), ("Autobus", 31)]);
        let subs = HashMap::new();
        assert_eq!(
            resolve_split_category_name(Some(30), None, &cats, &subs).as_deref(),
            Some("Doprava")
        );
        // podkategória nového modelu v CATEGORY_V1
        assert_eq!(
            resolve_split_category_name(Some(30), Some(31), &cats, &subs).as_deref(),
            Some("Autobus")
        );
        // -1 = nevyplnené (doc 1019 §3) → None, ID ostáva v položke
        assert_eq!(
            resolve_split_category_name(Some(-1), Some(-1), &cats, &subs),
            None
        );
        // ner resolvoiteľné → None, nikdy tiché zahodenie ID (D-135)
        assert_eq!(
            resolve_split_category_name(Some(77), None, &cats, &subs),
            None
        );
    }
}
