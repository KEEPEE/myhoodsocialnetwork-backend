#![cfg(feature = "module-finance")]
//! **WI 218 (F19b spike):** dôkaz hranice „`.emb` sa odmietne skôr, než
//! niečo dešifrujeme“ + kontrakt budúceho dešifrovača bez implementácie.
//!
//! **NIE JE TO MMEX-OM VYGENEROVANÉ a nie je to falošný `.emb`.** Súbory tu
//! sú vlastné scaffholdingy (deterministický pseudonáhodný obsah bez magic
//! SQLite). Skutočná fixtúra `encrypted.emb` neexistuje — WI 216: 8 slotov
//! v `tests/fixtures/mmex/manifest.json`, 0 binárnych súborov. Spike preto
//! **nič nedekryptuje a nič nefalšuje**: dokazuje iba poradie brán a to,
//! že dešifrovacia cesta končí menovitou chybou.
//!
//! Čo strážia (kritériá karty WI 218):
//! 1. `.emb` je odmietnutý **skôr, než sa súbor vôbec otvorí** — aj keby
//!    neexistoval, chyba je `EncryptedNotSupported`, nie `Io`; brána teda
//!    predchádza akémukoľvek čítaniu a dešifrovanie nie je vôbec možné,
//! 2. obsah bez plain-SQLite magic (podozrivý šifrovaný blob) neprejde ani
//!    pod príponou `.mmb` — druhá brána (`NotPlainSqlite`) platí pre
//!    hocijakú príponu,
//! 3. dešifrovač (`PendingEmbDecryptor`) vracia **menovitú chybu**
//!    `NotImplemented`, nie pokus; text chyby **neobsahuje heslo**
//!    (pravidlo ownera: heslá nevypisovať — testovacie heslo žije len tu),
//! 4. stráž WI 217 (`citatka_prijme_bak_a_odmieta_emb_aj_s_plain_sqlite_obsahom`)
//!    zostáva nedotknutá — tento súbor ju nenahradzuje, len dopĺňa.
//!
//! `probe_scheme` NIE JE `todo!()` (poznámka N1, review #2723): volateľná
//! cesta musí končiť menovitou chybou, nie panicom — panic by po napojení na
//! REST znamenal 500. Dôkaz je, že volateľná cesta končí menovitou chybou
//! (`probe_scheme_vracia_menovitu_chybu_nie_panic`) a brány čítačky sú pred
//! akýmkoľvek kryptografickým pokusom.
//!
//! Clean-room D-104: kód MMEX som nečítal.

use node::modules::finance_mmex::{
    open_mmb_readonly, EmbDecryptor, EmbDecryptorError, EmbSchemeKind, MmbReaderError,
    PendingEmbDecryptor,
};
use std::path::PathBuf;

/// Testovacie heslo **žije len v tomto súbore** (doc 1019 §7 bod 6:
/// „heslo v teste“). Nikdy nedostáva reálnu hodnotu, nikam sa neprepisuje
/// a nesmie sa objaviť v chybovom texte, wiki ani commite.
const TEST_PASSWORD: &str = "myhsn-wi218-test-password-not-a-real-secret";

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("myhsn-wi218-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dočasný adresár");
    dir
}

/// Deterministický pseudonáhodný obsah (xorshift64) — **scaffholding, nie
/// skutočný šifrovaný formát**: nemeriame z neho nič o schéme, len ukazuje,
/// že brány čítačky reagujú na obsah bez plain-SQLite magic.
fn pseudo_random_bytes(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x5DEECE66D;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state >> 24) as u8);
    }
    // poistka: scaffolding nesmie náhodou začínať magic plain SQLite 3
    if out.starts_with(b"SQLite format 3\0") {
        out[..16].copy_from_slice(b"not-sqlite-magic");
    }
    out
}

/// 1) `.emb` sa odmietne **skôr, než čítačka súbor vôbec otvorí**: cesta
///    neexistuje a aj tak je chyba `EncryptedNotSupported`, nie `Io`.
///    Tým je dokázané poradie — brána prípony pred akýmkoľvek I/O, a teda
///    pred akýmkoľvek pokusom o dešifrovanie.
#[test]
fn emb_sa_odmieta_este_pred_tym_nez_sa_subor_vobec_otvori() {
    let missing = PathBuf::from("/myhsn-wi218-toto-neexistuje/ucty.emb");
    let err = open_mmb_readonly(&missing, 64 * 1024 * 1024)
        .expect_err(".emb sa nikdy nesmie otvoriť");
    assert!(
        matches!(err, MmbReaderError::EncryptedNotSupported { .. }),
        "očakával som EncryptedNotSupported pred akýmkoľvek I/O, prišlo: {err}"
    );
    // `Io` by znamenalo, že čítačka siahla na súbor — to sa nesmie stať.
    assert!(
        !matches!(err, MmbReaderError::Io { .. }),
        "čítačka siahla na I/O skôr, než zamietla .emb"
    );
}

/// 2) Podozrivý šifrovaný blob (bez plain-SQLite magic): pod príponou `.emb`
///    padá na prvej bráne, pod príponou `.mmb` na druhej (`NotPlainSqlite`).
///    Obe brány držia, že dešifrovací pokus nenastane ani pri zámene prípon.
#[test]
fn podozrivy_sifrovany_blob_neprejde_ziadnou_priponou() {
    let dir = tmp_dir("blob");
    let blob = pseudo_random_bytes(4096);

    let as_emb = dir.join("ucty.emb");
    std::fs::write(&as_emb, &blob).expect("zapis scaffholding .emb");
    let err_emb = open_mmb_readonly(&as_emb, 64 * 1024 * 1024)
        .expect_err("scaffholding .emb sa nesmie otvoriť");
    assert!(
        matches!(err_emb, MmbReaderError::EncryptedNotSupported { .. }),
        "prvá brána (prípona) neplatí: {err_emb}"
    );

    let as_mmb = dir.join("ucty.mmb");
    std::fs::write(&as_mmb, &blob).expect("zapis scaffholding .mmb");
    let err_mmb = open_mmb_readonly(&as_mmb, 64 * 1024 * 1024)
        .expect_err("blob bez magic sa nesmie otvoriť ani ako .mmb");
    assert!(
        matches!(err_mmb, MmbReaderError::NotPlainSqlite { .. }),
        "druhá brána (magic) neplatí: {err_mmb}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 3) Dešifrovacia hranica: `PendingEmbDecryptor` vracia **menovitú chybu**
///    `NotImplemented` — nie pokus, nie paniku, nie falošný úspech. Text
///    chyby nesmie obsahovať testovacie heslo (pravidlo ownera).
#[test]
fn decifrovacia_hranica_vracia_menovitu_chybu_nie_pokus() {
    let dir = tmp_dir("decryptor");
    let emb = dir.join("ucty.emb");
    std::fs::write(&emb, pseudo_random_bytes(4096)).expect("zapis scaffholding .emb");

    let decryptor = PendingEmbDecryptor;
    let err = decryptor
        .open_decrypted(&emb, TEST_PASSWORD, 64 * 1024 * 1024)
        .expect_err("WI 218: dešifrovač nie je implementovaný — musí odmietnuť");
    match &err {
        EmbDecryptorError::NotImplemented { scheme, reason: _ } => {
            assert_eq!(*scheme, EmbSchemeKind::WxSqlite3);
        }
        other => panic!("očakával som NotImplemented, prišlo: {other}"),
    }
    let shown = err.to_string();
    assert!(
        !shown.contains(TEST_PASSWORD),
        "chyba nesmie obsahovať heslo (pravidlo ownera: heslá nevypisovať)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// Poznámka N1 (review #2723): hranica musí vrátiť chybu, nie panic. `todo!()`
// by sa po napojení na REST cestu prejavil ako 500 — tento test to uzemní.
#[test]
fn probe_scheme_vracia_menovitu_chybu_nie_panic() {
    let d = PendingEmbDecryptor;
    let r = d.probe_scheme(std::path::Path::new("neexistujuce.emb"));
    match r {
        Err(EmbDecryptorError::SchemeUnknown { .. }) => {}
        other => panic!("očakával som Err(SchemeUnknown), prišlo: {other:?}"),
    }
}
