//! Word suggestions for the virtual keyboard (completions + spelling fixes), Hunspell dictionaries.
//!
//! The dictionaries are not shipped: they are downloaded in the background from the open
//! `wooorm/dictionaries` repository (a language of the system keyboard: uk, en, de, ...) into `~/.local/share/wayvr/dictionaries/<lang>/` and
//! refreshed every few days. Searching runs on its own thread, never on the render thread.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, SystemTime},
};

const SOURCE: &str = "https://raw.githubusercontent.com/wooorm/dictionaries/main/dictionaries";
const REFRESH_EVERY: Duration = Duration::from_secs(4 * 24 * 3600);
/// languages the system keyboard has; only these are downloaded
static WANTED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

pub fn dict_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("wayvr").join("dictionaries")
}

fn user_dict_path() -> PathBuf {
    wlx_common::config_io::get_config_root().join("user-dictionary.txt")
}

enum Req {
    Query { lang: &'static str, word: String },
    ReloadUser,
    ReloadDicts,
}

#[derive(Default)]
struct Shared {
    /// (word the result is for, suggestions)
    result: Mutex<(String, Vec<String>)>,
    version: AtomicU64,
}

pub struct Engine {
    tx: Mutex<Sender<Req>>,
    shared: Arc<Shared>,
}

static ENGINE: OnceLock<Engine> = OnceLock::new();
static TX: OnceLock<Sender<Req>> = OnceLock::new();

pub fn engine() -> &'static Engine {
    ENGINE.get_or_init(|| {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let s2 = shared.clone();
        std::thread::Builder::new()
            .name("kbd-suggest".into())
            .spawn(move || worker(rx, s2))
            .ok();
        TX.get_or_init(|| tx.clone());
        Engine {
            tx: Mutex::new(tx),
            shared,
        }
    })
}

impl Engine {
    /// The system keyboard has this language: make sure its dictionary exists (downloaded in the
    /// background, once, then refreshed every few days).
    pub fn want(&self, lang: &'static str) {
        {
            let Ok(mut w) = WANTED.lock() else { return };
            if w.contains(&lang) {
                return;
            }
            w.push(lang);
        }
        let Some(tx) = TX.get().cloned() else { return };
        std::thread::Builder::new()
            .name("kbd-dict-update".into())
            .spawn(move || {
                if download_if_needed(lang) {
                    let _ = tx.send(Req::ReloadDicts);
                }
            })
            .ok();
    }

    pub fn query(&self, lang: &'static str, word: &str) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Req::Query {
                lang,
                word: word.to_string(),
            });
        }
    }

    /// The user "added" a word: it stops being an error
    pub fn add_user_word(&self, word: &str) {
        let w = word.trim().to_lowercase();
        if w.is_empty() {
            return;
        }
        let path = user_dict_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{w}");
        }
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Req::ReloadUser);
        }
    }

    pub fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Relaxed)
    }

    /// Suggestions for `word`, empty when the result is for another word
    pub fn result_for(&self, word: &str) -> Vec<String> {
        match self.shared.result.lock() {
            Ok(r) if r.0 == word => r.1.clone(),
            _ => Vec::new(),
        }
    }
}

struct Lang {
    dict: spellbook::Dictionary,
    /// lower-case stems, sorted (for completions)
    stems: Vec<String>,
}

fn load_lang(code: &str) -> Option<Lang> {
    let dir = dict_dir().join(code);
    let aff = std::fs::read_to_string(dir.join("index.aff")).ok()?;
    let dic = std::fs::read_to_string(dir.join("index.dic")).ok()?;
    let dict = spellbook::Dictionary::new(&aff, &dic).ok()?;
    let mut stems: Vec<String> = dic
        .lines()
        .skip(1)
        .filter_map(|l| {
            let stem = l.split('/').next()?.trim();
            if stem.is_empty() || stem.contains(' ') || stem.starts_with('+') || stem.chars().any(char::is_uppercase) {
                None
            } else {
                Some(stem.to_lowercase())
            }
        })
        .collect();
    stems.sort_unstable();
    stems.dedup();
    log::info!("Keyboard dictionary '{code}' loaded: {} stems", stems.len());
    Some(Lang { dict, stems })
}

fn load_user() -> HashSet<String> {
    std::fs::read_to_string(user_dict_path())
        .map(|t| t.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

fn worker(rx: Receiver<Req>, shared: Arc<Shared>) {
    let mut langs: HashMap<&'static str, Option<Lang>> = HashMap::new();
    let mut user = load_user();
    while let Ok(mut req) = rx.recv() {
        // only the newest query matters
        while let Ok(next) = rx.try_recv() {
            match (&req, &next) {
                (Req::Query { .. }, Req::Query { .. }) => req = next,
                (_, _) => {
                    handle_req(req, &mut langs, &mut user, &shared);
                    req = next;
                }
            }
        }
        handle_req(req, &mut langs, &mut user, &shared);
    }
}

fn handle_req(
    req: Req,
    langs: &mut HashMap<&'static str, Option<Lang>>,
    user: &mut HashSet<String>,
    shared: &Shared,
) {
    match req {
        Req::ReloadUser => *user = load_user(),
        Req::ReloadDicts => langs.clear(),
        Req::Query { lang, word } => {
            let entry = langs.entry(lang).or_insert_with(|| load_lang(lang));
            let out = entry.as_ref().map_or_else(Vec::new, |l| suggestions(l, user, &word));
            if let Ok(mut r) = shared.result.lock() {
                *r = (word, out);
            }
            shared.version.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Up to 3 suggestions: spelling fixes (when the word looks wrong) and completions
fn suggestions(l: &Lang, user: &HashSet<String>, word: &str) -> Vec<String> {
    if word.chars().count() < 2 {
        return Vec::new();
    }
    let lower = word.to_lowercase();
    let mut out: Vec<String> = Vec::new();
    let known = user.contains(&lower) || l.dict.check(word) || l.dict.check(&lower);

    let mut fixes = Vec::new();
    if !known {
        l.dict.suggest(word, &mut fixes);
        // a fix that is much shorter than what was typed is noise for a half-typed word
        let n = word.chars().count();
        let typed_upper = word.chars().next().is_some_and(char::is_uppercase);
        fixes.retain(|f| {
            f.chars().count() >= n
                && !f.contains([' ', '-'])
                && (typed_upper || !f.chars().next().is_some_and(char::is_uppercase))
        });
        // fixes that keep the beginning of the typed word first (people rarely mistype the start)
        let lw = lower.clone();
        fixes.sort_by_key(|f| {
            std::cmp::Reverse(f.to_lowercase().chars().zip(lw.chars()).take_while(|(a, b)| a == b).count())
        });
        fixes.truncate(4);
    }

    // completions: shortest stems that start with what is typed
    let start = l.stems.partition_point(|s| s.as_str() < lower.as_str());
    let mut comp: Vec<&String> = l.stems[start..]
        .iter()
        .take_while(|s| s.starts_with(&lower))
        .filter(|s| **s != lower)
        .take(400)
        .collect();
    comp.sort_by_key(|s| s.chars().count());

    let mut push = |w: String| {
        let w = match_case(word, &w);
        if w != word && !out.contains(&w) && out.len() < 3 {
            out.push(w);
        }
    };
    if comp.len() < 3 {
        // (almost) nothing continues this word: it is a typo, the fixes come first
        for f in fixes {
            push(f);
        }
        for c in comp.iter() {
            push((*c).clone());
        }
    } else {
        // a half-typed word: two completions, then the best fix
        for c in comp.iter().take(2) {
            push((*c).clone());
        }
        for f in fixes.into_iter().take(1) {
            push(f);
        }
        for c in comp.iter().skip(2) {
            push((*c).clone());
        }
    }
    out
}

/// "Прив" -> suggestions start with a capital; "ПРИВ" -> all capitals
fn match_case(typed: &str, cand: &str) -> String {
    let mut chars = typed.chars();
    let first_up = chars.next().is_some_and(char::is_uppercase);
    let rest: Vec<char> = chars.collect();
    let rest_up = !rest.is_empty() && rest.iter().all(|c| c.is_uppercase());
    if first_up && rest_up {
        cand.to_uppercase()
    } else if first_up {
        let mut c = cand.chars();
        c.next()
            .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
            .unwrap_or_default()
    } else {
        cand.to_string()
    }
}

/// Downloads a missing / old dictionary. Returns true when something new arrived.
fn download_if_needed(code: &str) -> bool {
    let dir = dict_dir().join(code);
    let dic = dir.join("index.dic");
    let age = std::fs::metadata(&dic)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok());
    if age.is_some_and(|a| a < REFRESH_EVERY) {
        return false;
    }
    match download_lang(code, &dir) {
        Ok(()) => {
            log::info!("Keyboard dictionary '{code}' updated");
            true
        }
        Err(e) => {
            log::warn!("Keyboard dictionary '{code}' not updated: {e:#}");
            false
        }
    }
}

fn fetch(url: &str) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    let mut resp = agent.get(url).call()?;
    let mut buf = Vec::new();
    resp.body_mut().as_reader().take(64 * 1024 * 1024).read_to_end(&mut buf)?;
    Ok(buf)
}

fn download_lang(code: &str, dir: &std::path::Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    // get everything first, write only when all parts arrived and the pair parses
    let aff = fetch(&format!("{SOURCE}/{code}/index.aff"))?;
    let dic = fetch(&format!("{SOURCE}/{code}/index.dic"))?;
    let license = fetch(&format!("{SOURCE}/{code}/license")).unwrap_or_default();
    spellbook::Dictionary::new(std::str::from_utf8(&aff)?, std::str::from_utf8(&dic)?)
        .map_err(|e| anyhow::anyhow!("downloaded dictionary is broken: {e:?}"))?;
    for (name, data) in [("index.aff", &aff), ("license", &license), ("index.dic", &dic)] {
        if data.is_empty() {
            continue;
        }
        let tmp = dir.join(format!("{name}.part"));
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, dir.join(name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_dictionaries() {
        let (Some(uk), Some(en)) = (load_lang("uk"), load_lang("en")) else {
            return; // dictionaries are downloaded at run time; nothing to test without them
        };
        let user = HashSet::new();
        let t = std::time::Instant::now();
        let a = suggestions(&uk, &user, "прив");
        let b = suggestions(&uk, &user, "привіт");
        let c = suggestions(&uk, &user, "превіт");
        let d = suggestions(&en, &user, "helo");
        let e = suggestions(&en, &user, "Wor");
        eprintln!("uk прив {a:?}\\nuk привіт {b:?}\\nuk превіт {c:?}\\nen helo {d:?}\\nen Wor {e:?}\\n{:?}", t.elapsed());
        assert!(!a.is_empty() && !c.is_empty() && !d.is_empty() && !e.is_empty());
        assert!(c.iter().any(|w| w == "привіт"));
        assert!(d.iter().any(|w| w == "hello"));
        assert!(e.iter().all(|w| w.starts_with('W') || w.starts_with('w')));
    }
}
