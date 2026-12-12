//! MYHSN-128: strop a rate-limit tvorby **group** kanálov.
//!
//! Problém: `POST /channels` nemal žiadny strop ani limit, takže jeden
//! registrovaný účet vedel uzol zaplaviť kanálmi (každý kanál = riadok v
//! `channels`, vlastné `seq_counters`, soľ, a pre group aj obálka
//! `CreateChannel` v logu). Rozhodnutie directora (MYHSN-128):
//!
//! * **strop 50 group kanálov na účet** (konfigurovateľné),
//! * **rate-limit `POST /channels`: 10/min na účet, 20/min na IP**,
//! * chyby sú strojové kódy `409 group_limit_reached` a `429 rate_limited`
//!   (nie 500),
//! * DM sa do stropu **nepočíta** — viď [`dm_exempt`] (dnes v backendu DM
//!   nie je, hook je projektívny).
//!
//! Prečo toto môže byť v pamäti a bez novej závislosti: limit je *okno
//! jednej minúty*. Účet ani IP si nepamätáme dlhšie, než okno, takže mapa
//! rastie len s prevádzkou v jednej minúte a [`CreateGate::prune`] ju drží
//! malú. Trvalá kvóta (50 kanálov) je naopak v SQLite — počítame ju
//! dotazom ([`crate::store::Store::count_group_channels`)], takže prežije
//! restart uzla a netreba žiadny nový store.
//!
//! **Bez novej závislosti (tvrdá brána CI `tools/notices.py --check`):**
//! klzné okno je ručne, len zo `std` (`HashMap`, `Mutex`, `SystemTime`).

use myhsn_core::channel::ChannelKind;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default stropu: 50 group kanálov, ktoré účet **vlastní** (rozhodnutie
/// directora MYHSN-128).
pub const DEFAULT_MAX_GROUP_CHANNELS_PER_ACCOUNT: u32 = 50;
/// Default: 10 vytvárajúcich požiadaviek za minútu na účet.
pub const DEFAULT_CREATE_PER_MINUTE_ACCOUNT: u32 = 10;
/// Default: 20 vytvárajúcich požiadaviek za minútu na IP.
pub const DEFAULT_CREATE_PER_MINUTE_IP: u32 = 20;

/// Dĺžka klzného okna v sekundách. Konštanta, nie položka konfigurácie:
/// director zadal limity „za minútu“ a dva nezávislé parametre (limit aj
/// okno) by umožnili nastaviť kombináciu, ktorú sme nikde nementovali.
pub const WINDOW_SECS: u64 = 60;

/// Nad tento počet kľúčov v oknách prebehol pri ďalšom meraní full-sweep
/// (`prune`), aby mapa nemohla rásť bez stropu pri útoku mnohými IP.
/// Hodnota je rádovo väčšia než očakávaná minútová prevádzka malého uzla.
const PRUNE_THRESHOLD: usize = 1024;

/// TOML sekcia `[channels]` — **voliteľná**; jej absencia znamená defaulty
/// (spätná kompatibilita: existujúci `node.toml` bez sekcie sa spustí bez
/// zásahu operátora — rovnaký vzor ako `[media]`, `[calls]`, `[http]`).
///
/// `deny_unknown_fields` je **nutnosť**, nie ozoba: bez neho sa preklep v
/// kľúči (napr. `max_group_channels_per_acount`) ticho prehliadne a nastúpia
/// východzie limity 50/10/20 namiesto zamýšľaných. Operátor by si myslel, že
/// uzol je chránený prísnejším stropom, a nebol by. Rovnaký vzor riešil WI-84
/// pre ostatné sekcie (nález 2) a MYHSN-124 pre celý súbor.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelsConfig {
    /// Strop group kanálov, ktorých je účet ownerom. `0` = žiadny group
    /// kanál (úplné zavretie funkcie), nie „žiadny strop“.
    #[serde(default = "default_max_group_channels")]
    pub max_group_channels_per_account: u32,
    /// Limit `POST /channels` na účet za okno [`WINDOW_SECS`]. `0` =
    /// žiadna tvorba kanálov.
    #[serde(default = "default_create_per_minute_account")]
    pub create_per_minute_account: u32,
    /// Limit `POST /channels` na IP za okno [`WINDOW_SECS`]. `0` =
    /// žiadna tvorba kanálov z tej ktorej IP.
    #[serde(default = "default_create_per_minute_ip")]
    pub create_per_minute_ip: u32,
}

fn default_max_group_channels() -> u32 {
    DEFAULT_MAX_GROUP_CHANNELS_PER_ACCOUNT
}
fn default_create_per_minute_account() -> u32 {
    DEFAULT_CREATE_PER_MINUTE_ACCOUNT
}
fn default_create_per_minute_ip() -> u32 {
    DEFAULT_CREATE_PER_MINUTE_IP
}

impl Default for ChannelsConfig {
    fn default() -> Self {
        Self {
            max_group_channels_per_account: DEFAULT_MAX_GROUP_CHANNELS_PER_ACCOUNT,
            create_per_minute_account: DEFAULT_CREATE_PER_MINUTE_ACCOUNT,
            create_per_minute_ip: DEFAULT_CREATE_PER_MINUTE_IP,
        }
    }
}

/// Zdroj času. Celé okno pracuje s **unix milisekundami** (`u64`), nie s
/// `Instant` — `Instant` sa nedá zostaviť v teste, a práve preto by
/// testy záviseli od reálneho času (flaky). Produkčný uzol používa
/// [`SystemClock`], testy [`ManualClock`].
pub trait Clock: Send + Sync + std::fmt::Debug {
    /// Aktuálny čas v milisekundách od unix epoch.
    fn now_ms(&self) -> u64;
}

/// Produkčné hodiny (systémový čas). Skok NTP sa správa ako zmena `now`:
/// okno sa posunie, čo je pre limit jednej minúty prijateľné (limit je
/// ochrana pred zaplavením, nie fakturačné meranie).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }
}

/// Testovacie hodiny: čas nastavuje test, takže testy limity sú
/// deterministické (žiadne `sleep`, žiadne pretečenie okna medzi dvoma
/// volaniami).
#[derive(Debug, Default)]
pub struct ManualClock {
    ms: AtomicU64,
}

impl ManualClock {
    pub fn new(ms: u64) -> Self {
        Self {
            ms: AtomicU64::new(ms),
        }
    }
    pub fn set(&self, ms: u64) {
        self.ms.store(ms, Ordering::Relaxed);
    }
    pub fn advance(&self, delta_ms: u64) {
        self.ms.fetch_add(delta_ms, Ordering::Relaxed);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.ms.load(Ordering::Relaxed)
    }
}

/// Odmietnuté prekročenie rate-limitu. `retry_after_ms` je istota, kedy
/// sa uvoľní najstarší zásah v okne — handler z neho robí `Retry-After`.
#[derive(Debug, Clone, Copy)]
pub struct RateLimited {
    pub retry_after_ms: u64,
}

/// Kľúč okna: buď účet (autentizovaná časť), alebo TCP peer IP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Account([u8; 32]),
    Ip(IpAddr),
}

/// Zdieľaná brána `POST /channels`: klzné okno per účet a per IP.
///
/// `Arc<CreateGate>` patrí do routera (axum `Extension`), takže všetky
/// požiadavky uzla zdieľajú jeden počet. Vnútorný `Mutex` drží len
/// čisté počítadlo — žiadne I/O, žiadne `.await` pod zámkom.
#[derive(Debug)]
pub struct CreateGate {
    cfg: ChannelsConfig,
    clock: Arc<dyn Clock>,
    windows: Mutex<Windows>,
}

#[derive(Debug, Default)]
struct Windows {
    by_account: HashMap<[u8; 32], Vec<u64>>,
    by_ip: HashMap<IpAddr, Vec<u64>>,
}

impl CreateGate {
    /// Brána s defaultnými hodinami (produkcia).
    pub fn new(cfg: ChannelsConfig) -> Self {
        Self::with_clock(cfg, Arc::new(SystemClock))
    }

    /// Brána s injektovanými hodinami — testy tu nastavia `ManualClock`.
    pub fn with_clock(cfg: ChannelsConfig, clock: Arc<dyn Clock>) -> Self {
        Self {
            cfg,
            clock,
            windows: Mutex::new(Windows::default()),
        }
    }

    pub fn config(&self) -> &ChannelsConfig {
        &self.cfg
    }

    /// Limit na účet. Kľúčom je id účtu, nie token: jeden účet má viac
    /// session tokenov a limit má zmysel per účet (rozhodnutie directora).
    pub fn check_account(&self, account: &[u8; 32]) -> Result<(), RateLimited> {
        self.check(Key::Account(*account), self.cfg.create_per_minute_account)
    }

    /// Limit na IP. `None` = peer IP nepoznáme — server beží bez
    /// `into_make_service_with_connect_info` (integrné testy volajú
    /// router `oneshot` bez soketu). Vtedy IP bucket **nie je** aplikovaný:
    /// nemáme čo kľúčovať a zlepenie všetkých bez-IP požiadaviek do jedného
    /// vedľa by bolo horšie. Produkčná cesta (`main.rs`) connect info má
    /// — a limit na účet zlyháva otvorene **nikdy**, takže účet je bránený
    /// vždy. Práve preto `X-Forwarded-For` nepoužívame: hlavičku falšuje
    /// každý klient, kým TCP peer je to, čo uzol naozaj vidí.
    pub fn check_ip(&self, ip: Option<IpAddr>) -> Result<(), RateLimited> {
        match ip {
            Some(ip) => self.check(Key::Ip(ip), self.cfg.create_per_minute_ip),
            None => Ok(()),
        }
    }

    /// Zaznamenaj pokus a rozhodni. Pri odmietnutí **nezaznamenávame**
    /// ďalší zásah (inak by sa okno pri neustálom obťažovaní nikdy
    /// neuvolnilo).
    fn check(&self, key: Key, limit: u32) -> Result<(), RateLimited> {
        let now = self.clock.now_ms();
        let window_ms = WINDOW_SECS.saturating_mul(1000);
        let mut guard = lock_windows(&self.windows);
        if guard.by_account.len() + guard.by_ip.len() > PRUNE_THRESHOLD {
            prune(&mut guard, now, window_ms);
        }
        let hits = match key {
            Key::Account(a) => guard.by_account.entry(a).or_default(),
            Key::Ip(ip) => guard.by_ip.entry(ip).or_default(),
        };
        hits.retain(|t| now.saturating_sub(*t) < window_ms);
        if hits.len() >= limit as usize {
            let oldest = hits.iter().copied().min().unwrap_or(now);
            let retry = (oldest + window_ms).saturating_sub(now);
            if hits.is_empty() {
                // prázdne vecy neponechávame v mape (kľúč už nie je živý)
                match key {
                    Key::Account(a) => {
                        guard.by_account.remove(&a);
                    }
                    Key::Ip(ip) => {
                        guard.by_ip.remove(&ip);
                    }
                }
            }
            return Err(RateLimited {
                retry_after_ms: retry.max(1),
            });
        }
        hits.push(now);
        Ok(())
    }
}

/// Zámok, ktorý nepanikári ani po panike iného handleru (rovnaký vzor ako
/// [`crate::api::lock`] — uzol musí žiť).
fn lock_windows(m: &Mutex<Windows>) -> MutexGuard<'_, Windows> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Vyhoď kľúče, ktorých okno už neobsahuje žiadny zásah. Volané len pri
/// prekročení [`PRUNE_THRESHOLD`], takže bežná cesta nič neprechádza.
fn prune(w: &mut Windows, now: u64, window_ms: u64) {
    prune_map(&mut w.by_account, now, window_ms);
    prune_map(&mut w.by_ip, now, window_ms);
}

fn prune_map<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Vec<u64>>, now: u64, window_ms: u64) {
    for hits in map.values_mut() {
        hits.retain(|t| now.saturating_sub(*t) < window_ms);
    }
    map.retain(|_, hits| !hits.is_empty());
}

/// **MYHSN-128, DM exemption:** počítajú sa kanály tohto druhu do stropu
/// group kanálov na účet? `true` = **nie** (exempt).
///
/// DoD hovoria, že „každá DM konverzácia je group kanál“ — na tomto
/// backendu to platí **projektívne**: DM v backendu dnes neexistuje.
/// `ChannelKind` má len `Wall | Chat | Mixed` (`crates/core/src/channel.rs`)
/// a `grep -rni "\bdm\b|direct message|priamy chat" crates/ --include=*.rs`
/// vráti 0 nálezov. Hook teda dnes vracia `false` pre všetky existujúce
/// druhy — je napojený v handleri a je **preukazne inertný**, nie
/// dekoratívny.
///
/// Match je **bez wildcardu** zámerne: keď core pridá ďalší druh kanála
/// (napr. `Dm = 3`), tento match prestane kompilovať a autor musí vedome
/// rozhodnúť, či nový druh spadá pod strop. Exempt **nemôže** byť
/// založený na názve kanála — názov volí klient, takže by to bolo
/// obídenie stropu (`name = "dm:..."`).
pub fn dm_exempt(kind: ChannelKind) -> bool {
    match kind {
        ChannelKind::Wall => false,
        ChannelKind::Chat => false,
        ChannelKind::Mixed => false,
        // F18a (MYHSN-76, D-35): ledger kanál (kniha) nie je DM — nie je
        // exempt. Cez POST /channels sa aj tak nedostane (`ledger_reserved`),
        // ale `count_group_channels` počíta kanály podľa `owner` a ledger
        // kanály ownera majú, preto kniha slot účetovho stropu skutočne
        // berie. Vedomá voľba: financie nesmú strop group kanálov obísť.
        ChannelKind::Ledger => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate_with(clock: &Arc<ManualClock>, acct: u32, ip: u32) -> CreateGate {
        CreateGate::with_clock(
            ChannelsConfig {
                max_group_channels_per_account: 50,
                create_per_minute_account: acct,
                create_per_minute_ip: ip,
            },
            clock.clone(),
        )
    }

    /// Defaulty sekcie `[channels]` sú presne čísla directora.
    #[test]
    fn myhsn128_defaults_are_directors_numbers() {
        let cfg = ChannelsConfig::default();
        assert_eq!(cfg.max_group_channels_per_account, 50);
        assert_eq!(cfg.create_per_minute_account, 10);
        assert_eq!(cfg.create_per_minute_ip, 20);
    }

    /// 11. pokus v jednom okne = rate_limited, 10. ešte prejde.
    #[test]
    fn myhsn128_account_window_rejects_eleventh_attempt() {
        let clock = Arc::new(ManualClock::new(1_000_000));
        let gate = gate_with(&clock, 10, 20);
        let acct = [7u8; 32];
        for i in 0..10 {
            gate.check_account(&acct)
                .unwrap_or_else(|e| panic!("{i}. pokus musí prejsť, prišlo {e:?}"));
        }
        let err = gate.check_account(&acct).unwrap_err();
        assert!(err.retry_after_ms > 0 && err.retry_after_ms <= 60_000);
    }

    /// Okno je klzné, nie pevné: po posunutí času o okno celý povolí.
    #[test]
    fn myhsn128_window_slides_after_window() {
        let clock = Arc::new(ManualClock::new(0));
        let gate = gate_with(&clock, 2, 20);
        let acct = [1u8; 32];
        assert!(gate.check_account(&acct).is_ok());
        clock.set(30_000);
        assert!(gate.check_account(&acct).is_ok());
        assert_eq!(
            gate.check_account(&acct).unwrap_err().retry_after_ms,
            30_000,
            "najstarší zásah je v 0, okno končí v 60 000"
        );
        // o sekundu neskôr už najstarší zásah vypadol z okna
        clock.set(60_001);
        assert!(gate.check_account(&acct).is_ok());
    }

    /// Limit na účet nevidí iný účet; limit na IP je nezávislý od účtu.
    #[test]
    fn myhsn128_keys_are_independent() {
        let clock = Arc::new(ManualClock::new(500));
        let gate = gate_with(&clock, 1, 1);
        assert!(gate.check_account(&[1u8; 32]).is_ok());
        assert!(gate.check_account(&[2u8; 32]).is_ok());
        assert!(gate.check_account(&[1u8; 32]).is_err());
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        assert!(gate.check_ip(Some(ip)).is_ok());
        assert!(gate.check_ip(Some(ip)).is_err());
        assert!(gate.check_ip(Some("203.0.113.10".parse().unwrap())).is_ok());
    }

    /// `check_ip(None)` = nepoznáme peer → IP bucket sa neaplikuje
    /// (dokumentované správanie, nie tichá chyba).
    #[test]
    fn myhsn128_ip_limit_fails_open_without_peer() {
        let clock = Arc::new(ManualClock::new(0));
        let gate = gate_with(&clock, 100, 1);
        for _ in 0..50 {
            assert!(gate.check_ip(None).is_ok());
        }
    }

    /// Odmietnutý pokus **nesmie** predĺžiť okno iným zásahom.
    #[test]
    fn myhsn128_rejected_attempt_does_not_extend_window() {
        let clock = Arc::new(ManualClock::new(0));
        let gate = gate_with(&clock, 1, 20);
        let acct = [3u8; 32];
        assert!(gate.check_account(&acct).is_ok());
        for t in [1_000, 2_000, 59_000] {
            clock.set(t);
            assert!(gate.check_account(&acct).is_err(), "v okne {t} sa nesmie pustiť");
        }
        clock.set(60_000);
        assert!(gate.check_account(&acct).is_ok(), "pri 60 000 už okno neplatí");
    }

    /// Full-sweep pri veľkom počte kľúčov nesmie vymazať živé okno.
    #[test]
    fn myhsn128_prune_keeps_live_windows() {
        let clock = Arc::new(ManualClock::new(0));
        let gate = gate_with(&clock, 1, 1);
        let acct = [9u8; 32];
        assert!(gate.check_account(&acct).is_ok());
        // nahustíme viac kľúčov než PRUNE_THRESHOLD, potom overíme, že
        // živé okno stále bráni
        for i in 0..(PRUNE_THRESHOLD as u32 + 10) {
            let ip = IpAddr::from([203, 0, (i / 256) as u8, (i % 256) as u8]);
            let _ = gate.check_ip(Some(ip));
        }
        assert!(gate.check_account(&acct).is_err());
    }

    /// DM hook je dnes inertný pre **každý** existujúci druh kanála:
    /// strop teda platí pre všetky group kanály, ktoré backend pozná.
    #[test]
    fn myhsn128_dm_exemption_is_inert_for_every_existing_kind() {
        for kind in [ChannelKind::Wall, ChannelKind::Chat, ChannelKind::Mixed] {
            assert!(
                !dm_exempt(kind),
                "{kind:?} sa MUST počítavať do stropu — DM v backendu neexistuje"
            );
        }
    }
}
