#!/usr/bin/env python3
"""
WI 374 — clean-room writer dvoch MMEX-shaped fixtúr (D-104 / D-87).

Prečo existuje: §7 fixtúry (wiki doc 1019) nedokazujú dve vetvy produkčného
importu — legacy vetvu splitov a PARENTID vetvu `SUBCATEGID`. Karta WI 374
žiadá fixtúry, ktoré obe vetvy urobia živými.

Clean-room (dokazovateľné, nie formalita):
  * kód MMEX (GPL) sa NEČÍTA — žiadny jeho zdroj ani `tables.sql` sa
    nepoužíva a nepoužije;
  * každý `CREATE TABLE` v oboch súboroch je DOSLOVNÝ DDL odčítaný z
    `sqlite_master` fixtúr, ktoré už v tomto repozitári ležia
    (`../legacy_v1.5.mmb`, `../legacy_v1.6.mmb`);
  * `PRAGMA user_version` a kľúče `INFOTABLE_V1` sú hodnoty namerané na
    príslušnej reálnej fixtúre;
  * konvencie hodnôt (`ACCOUNTTYPE 'Checking'`, `STATUS 'Open'`,
    `TRANSDATE 'YYYY-MM-DD'`, `-1` = nevyplnené v `CATEGID`/`SUBCATEGID`/
    `TOACCOUNTID`) sú odčítané z riadkov tých istých fixtúr.

Skript je deterministický: jeho opakované spustenie musí dať byte-identické
súbory (overené `sha256sum`), inak nie je dôkazom pôvodu.

Použitie: `python3 gen_wi374_fixtures.py` (súbory napíše vedľa seba, do
adresára fixtúr).
"""
import os
import sqlite3

HERE = os.path.dirname(os.path.abspath(__file__))
FIXDIR = os.path.dirname(HERE)
V15 = os.path.join(FIXDIR, "legacy_v1.5.mmb")
V16 = os.path.join(FIXDIR, "legacy_v1.6.mmb")


def ddl_of(db_file: str, table: str) -> str:
    """CREATE TABLE presne tak, ako ho uchováva existujúca fixtúra."""
    con = sqlite3.connect(f"file:{db_file}?mode=ro", uri=True)
    try:
        row = con.execute(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name=?", (table,)
        ).fetchone()
    finally:
        con.close()
    if row is None or row[0] is None:
        raise SystemExit(f"chýba DDL tabuľky {table} v {db_file}")
    return row[0]


def create(path: str, statements, user_version: int) -> None:
    if os.path.exists(path):
        os.remove(path)
    con = sqlite3.connect(path)
    try:
        for s in statements:
            con.execute(s)
        con.execute(f"PRAGMA user_version = {user_version}")
        con.commit()
    finally:
        con.close()


# ---------------------------------------------------------------------------
# A) legacy_splits_v1.5.mmb — legacy model (SUBCATEGORY_V1) S riadkami splitov
# ---------------------------------------------------------------------------
STMTS_A = [
    ddl_of(V15, t)
    for t in (
        "INFOTABLE_V1",
        "ACCOUNTLIST_V1",
        "CURRENCYFORMATS_V1",
        "PAYEE_V1",
        "CATEGORY_V1",
        "SUBCATEGORY_V1",
        "CHECKINGACCOUNT_V1",
        "SPLITTRANSACTIONS_V1",
    )
]

# ---------------------------------------------------------------------------
# B) parentid_subcateg_v1.6.mmb — PARENTID model (CATEGORY_V1.PARENTID),
#    ktorého transakčné tabuľky si STĹPEC SUBCATEGID ešte ponechali
# ---------------------------------------------------------------------------
# Schéma 1.6.4 má PARENTID a už NEMÁ SUBCATEGORY_V1; CHECKINGACCOUNT_V1 a
# SPLITTRANSACTIONS_V1 sa preberajú z 1.5.21, lebo SQLite pri in-place
# upgrade stĺpec neodstráni — to je presne tvar, ktorý opisuje
# `mmex_import.rs:184-188` a ktorý spracováva PARENTID vetva
# (`mmex_import.rs:1215`).
STMTS_B = [
    ddl_of(V16, "INFOTABLE_V1"),
    ddl_of(V16, "ACCOUNTLIST_V1"),
    ddl_of(V16, "CURRENCYFORMATS_V1"),
    ddl_of(V16, "PAYEE_V1"),
    ddl_of(V16, "CATEGORY_V1"),
    ddl_of(V15, "CHECKINGACCOUNT_V1"),
    ddl_of(V15, "SPLITTRANSACTIONS_V1"),
]


def fill(path: str, legacy: bool) -> None:
    con = sqlite3.connect(path)
    c = con.cursor()

    # INFOTABLE_V1: kľúče aj názvy stĺpcov odčítané z reálnej fixtúry
    c.executemany(
        "INSERT INTO INFOTABLE_V1 (INFONAME, INFOVALUE) VALUES (?, ?)",
        [
            ("DATAVERSION", "3"),
            ("MMEXVERSION", "1.5.21" if legacy else "1.6.4"),
            ("CREATEDATE", "2026-12-07"),
            ("DATEFORMAT", "%Y-%m-%d"),
            ("BASECURRENCYID", "2"),
            ("USERNAME", "WI374 clean-room synthetic (NIE MMEX)"),
        ],
    )

    # mena: 1.5.21 schéma ešte NEMÁ CURRENCY_TYPE (merané table_info),
    # preto sa stĺpce skladajú z toho, čo tabuľka naozaj má
    cur_cols = {r[1] for r in c.execute("PRAGMA table_info(CURRENCYFORMATS_V1)")}
    cur_vals = {
        "CURRENCYID": 2,
        "CURRENCYNAME": "European euro",
        "PFX_SYMBOL": "",
        "SFX_SYMBOL": "",
        "DECIMAL_POINT": ".",
        "GROUP_SEPARATOR": "",
        "UNIT_NAME": "",
        "CENT_NAME": "",
        "SCALE": 100,
        "BASECONVRATE": 1,
        "CURRENCY_SYMBOL": "EUR",
        "CURRENCY_TYPE": "Fiat",
    }
    cols = [k for k in cur_vals if k in cur_cols]
    c.execute(
        f"INSERT INTO CURRENCYFORMATS_V1 ({','.join(cols)}) "
        f"VALUES ({','.join('?' * len(cols))})",
        [cur_vals[k] for k in cols],
    )

    c.execute(
        "INSERT INTO ACCOUNTLIST_V1 (ACCOUNTID, ACCOUNTNAME, ACCOUNTTYPE, ACCOUNTNUM,"
        " STATUS, NOTES, HELDAT, WEBSITE, CONTACTINFO, ACCESSINFO, INITIALBAL,"
        " FAVORITEACCT, CURRENCYID) VALUES (1,'Split ucet','Checking','','Open',"
        " '','','','','',500.0,'FALSE',2)"
    )
    c.execute(
        "INSERT INTO PAYEE_V1 (PAYEEID, PAYEENAME, CATEGID) VALUES (1,'Tankovanie',-1)"
    )

    if legacy:
        # PREKRYV ID je zámer: koreň 7 aj podradené 7 existujú súčasne.
        # Ak import siahol do nesprávneho ID priestoru, dostaneme
        # 'Koren-sedem' namiesto 'Doprava:Pod-sedem' (trieda chyby WI 369).
        c.executemany(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME) VALUES (?, ?)",
            [(1, "Doprava"), (7, "Koren-sedem")],
        )
        c.executemany(
            "INSERT INTO SUBCATEGORY_V1 (SUBCATEGID, SUBCATEGNAME, CATEGID)"
            " VALUES (?, ?, ?)",
            [(7, "Pod-sedem", 1), (8, "Pod-osem", 1)],
        )
        # 100 = hlavička splitu (bez kategórie), 101 = CATEGID+SUBCATEGID
        c.executemany(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID,"
            " PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, TRANSACTIONNUMBER, NOTES,"
            " CATEGID, SUBCATEGID, TRANSDATE, FOLLOWUPID, TOTRANSAMOUNT)"
            " VALUES (?,?, -1, 1, 'Withdrawal', ?, '', '', '', ?, ?, '2025-03-05', -1, 0)",
            [(100, 1, 100.0, -1, -1), (101, 1, 30.0, 1, 7)],
        )
        # dva riadky viazané na 100 (60 + 40 = 100), tretí s prasknutým
        # TRANSID = nepoužitý detail, ktorý `not_imported` musí menovať
        c.executemany(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID,"
            " SUBCATEGID, SPLITTRANSAMOUNT) VALUES (?,?, -1, ?, ?)",
            [(1001, 100, 7, 60.0), (1002, 100, 8, 40.0), (1003, 999, 7, 5.0)],
        )
    else:
        # podradená kategória je RIADOK CATEGORY_V1 s PARENTID
        c.executemany(
            "INSERT INTO CATEGORY_V1 (CATEGID, CATEGNAME, ACTIVE, PARENTID)"
            " VALUES (?,?,1,?)",
            [(1, "Doprava", -1), (2, "Palivo", 1), (3, "Jedlo", -1)],
        )
        # 200: CATEGID koreň + SUBCATEGID na podradený riadok → PARENTID
        # vetva musí dať 'Doprava:Palivo'; 201: kontrola koreňa; 202: split
        c.executemany(
            "INSERT INTO CHECKINGACCOUNT_V1 (TRANSID, ACCOUNTID, TOACCOUNTID,"
            " PAYEEID, TRANSCODE, TRANSAMOUNT, STATUS, TRANSACTIONNUMBER, NOTES,"
            " CATEGID, SUBCATEGID, TRANSDATE, FOLLOWUPID, TOTRANSAMOUNT)"
            " VALUES (?,?, -1, 1, 'Withdrawal', ?, '', '', '', ?, ?, '2025-04-05', -1, 0)",
            [(200, 1, 50.0, 1, 2), (201, 1, 80.0, 3, -1), (202, 1, 100.0, -1, -1)],
        )
        c.executemany(
            "INSERT INTO SPLITTRANSACTIONS_V1 (SPLITTRANSID, TRANSID, CATEGID,"
            " SUBCATEGID, SPLITTRANSAMOUNT) VALUES (?,?,?, ?, ?)",
            [(2001, 202, -1, 2, 60.0), (2002, 202, 3, -1, 40.0), (2003, 888, 1, -1, 7.0)],
        )

    con.commit()
    con.close()


def main() -> None:
    a = os.path.join(FIXDIR, "legacy_splits_v1.5.mmb")
    b = os.path.join(FIXDIR, "parentid_subcateg_v1.6.mmb")
    create(a, STMTS_A, 7)
    create(b, STMTS_B, 18)
    fill(a, legacy=True)
    fill(b, legacy=False)
    for path in (a, b):
        con = sqlite3.connect(path)
        uv = con.execute("PRAGMA user_version").fetchone()[0]
        ic = con.execute("PRAGMA integrity_check").fetchone()[0]
        n_split = con.execute("SELECT count(*) FROM SPLITTRANSACTIONS_V1").fetchone()[0]
        has_sub = con.execute(
            "SELECT count(*) FROM pragma_table_info('CHECKINGACCOUNT_V1')"
            " WHERE name='SUBCATEGID'"
        ).fetchone()[0]
        con.close()
        print(
            f"{os.path.basename(path)}: user_version={uv} integrity={ic} "
            f"size={os.path.getsize(path)}B split_rows={n_split} "
            f"CHECKINGACCOUNT_V1.SUBCATEGID={has_sub}"
        )


if __name__ == "__main__":
    main()
