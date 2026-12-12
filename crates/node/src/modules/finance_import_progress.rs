#![cfg(feature = "module-finance")]
//! **WI 564 (MYHSN-94 medzera):** priebeh importu `.mmb` v % — mechanismus,
//! ktorým udalosti putujú od write-knižnice k klientom, a dôvody, prečo
//! práve tento.
//!
//! # Prečo commit REST nie je sám osebe priebeh
//!
//! `POST /m/finance/books/{b}/import/commit` je **request-scoped**:
//! jediné, čo počas neho klient vidí, je JSON odpoveď na konci (WI 255 —
//! tenká brána nad [`super::finance::mmex_import::import_mmb`]). Žiadny
//! push v strede requestu na HTTP neexistuje a nový transport
//! zaviesť nechceme (karta 564: „progress eventy cez WS/ingest kanál“,
//! lane D-47 — žiadny nový subsystém).
//!
//! # Prečo nie ledger kanál knihy
//!
//! Záznamy ledger kanála knihy sa **vedome neposúvajú pushom** (F18a,
//! D-35: WS relácia nemá autentizáciu, push by porušil „kniha viditeľná
//! len členom“ — kanál knihy nie je v epochách a jeho `fin.op` sa
//! nikam nebroadcast-uje). Priebeh by preto nemohol cestovať ledgerom
//! knihy ani bez toho, porušiť tú istú súkromnosť.
//!
//! # Čo sa použilo — najbližší existujúci push mechanizmus
//!
//! Jediný push mechanizmus, ktorý uzol má, je filtrovaný broadcast
//! [`crate::ws::WsState`]/[`crate::ws::WsBroadcaster`] (MsgType brána podľa
//! capov z `Hello`). Wire slovník je pre starých klientov uzamknutý
//! (neznámy MsgType → Dart apka zahodí reláciu a reconnect loop;
//! `RecordKind` je uzavretá abeceda), preto priebeh nedostal nový druh
//! záznamu, ale **nový MsgType 12 `ImportProgress` za novým client capom
//! `"import_progress"`** — presne ten istý aditívny vzor, ktorým repo
//! rozšírilo WS už trikrát (`RoleUpdate`/cap `"roles"` F14a,
//! `ChannelRoleUpdate`/cap `"channels"` F14c, `ModuleUpdate`/cap
//! `"modules"` F17a). Klient, ktorý cap v `Hello` neposiela, frame
//! nikdy nedostane; stará apka sa nemení.
//!
//! Payload nese iba hex id knihy, percento a počty operácií — žiadny
//! obsah transakcií. REST odpoveď commitu sa nemení (byte-pinned
//! kontraktová fixtúra WI 308 ostáva platná); priebeh je aditívny
//! (D-69).
//!
//! # Kde sa udalosti rodenia
//!
//! Write-knižnica ([`super::finance::mmex_import::import_mmb_with_progress`])
//! reportuje `(pct, processed, total)` po každom prekročení
//! percentuálnej hranice v op-loop-e jednej transakcie — táto
//! knižnica nevie o transporte, sink dostáva commit handler nižšie.
//! CSV/QIF/OFX vetvy commitu priebeh nemajú (karta 564 siaha len na
//! `.mmb`; write-cesta je jedna, D-37, takže napojiť sa dá rovnakým
//! sinkom kedykoľvek).

use crate::ws::WsBroadcaster;

/// Zostaví sink pre write-knižnicu importu: každé volanie
/// `(pct, processed, total)` pushne `ImportProgress` (MsgType 12) tým
/// WS reláciám, ktoré v `Hello` deklarovali cap `"import_progress"`.
/// Bez WS rukoväte (napr. testy bez brodacastera) je sink tichý —
/// write-knižnica o transporte nevie a jej správanie sa nemení.
pub(crate) fn ws_progress_sink<'a>(
    book_id: &'a str,
    ws: &'a Option<WsBroadcaster>,
) -> impl FnMut(u8, usize, usize) + 'a {
    move |pct: u8, processed: usize, total: usize| {
        if let Some(ws) = ws {
            ws.broadcast_import_progress(book_id, pct, processed as i64, total as i64);
        }
    }
}
