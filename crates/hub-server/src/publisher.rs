//! Context publisher (docs/architecture.md §4.2): one file per listed profile plus
//! `_defaults.json` in `<state>/context/`, read by the Hermes plugin with no network.
//! The hub owns WHAT is injected (modules, piece modes, inline data); the plugin
//! renders.
//!
//! Triggers: registry change (API write / reload) → now; `ContextBus::notify(module)`
//! → debounced; a periodic tick (catches missed events). Every run recomputes every
//! file but writes only those whose content changed (dir 0700, files 0600, tmp +
//! rename); `generated_at` is the time the content last changed, so an idle hub
//! never touches the disk. Files of profiles no longer listed are removed (a stale
//! file must not keep granting modules).
use crate::modules::HubModule;
use hub_core::{
    modules::{Mode, PieceInfo, PieceSource},
    profiles::{self, Loaded, Resolved},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const FORMAT: u64 = 1;

/// Data of an `Inline` piece: `at` = when the module produced it (the plugin drops
/// it once older than the piece's `max_age_s`).
#[derive(Debug, Clone, PartialEq)]
pub struct Inline {
    pub at: u64,
    pub data: Value,
}

pub enum Msg {
    Registry,
    Notify(&'static str),
}

/// Wakes the publisher. Cheap to clone; sends never block and never fail loudly.
#[derive(Clone)]
pub struct ContextBus {
    tx: mpsc::Sender<Msg>,
}

impl ContextBus {
    pub fn new() -> (Self, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::channel();
        (ContextBus { tx }, rx)
    }

    /// A module's inline data changed (debounced).
    #[allow(dead_code)] // first caller: the codex module (phase 3b)
    pub fn notify(&self, module: &'static str) {
        let _ = self.tx.send(Msg::Notify(module));
    }

    /// The registry changed: republish now.
    pub fn registry_changed(&self) {
        let _ = self.tx.send(Msg::Registry);
    }
}

/// One profile's context file (without `generated_at`, added at write time).
pub fn file_for(
    res: &Resolved,
    rev: u64,
    inline: &dyn Fn(&'static PieceInfo) -> Option<Inline>,
) -> Value {
    let pieces: Vec<Value> = res
        .pieces
        .iter()
        .map(|(p, mode)| {
            let mut v = json!({ "id": p.id, "mode": mode.as_str() });
            // inline data only for enabled pieces of modules this profile lists
            if p.source == PieceSource::Inline && *mode == Mode::Always {
                if let Some(i) = inline(p) {
                    v["data_at"] = i.at.into();
                    v["data"] = i.data;
                }
            }
            v
        })
        .collect();
    json!({
        "v": FORMAT,
        "profile": res.name,
        "rev": rev,
        "modules": res.modules,
        "pieces": pieces,
    })
}

/// Every file of a registry: `_defaults` + each listed profile (file stem → content).
pub fn files(
    l: &Loaded,
    inline: &dyn Fn(&'static PieceInfo) -> Option<Inline>,
) -> BTreeMap<String, Value> {
    std::iter::once(profiles::DEFAULTS.to_string())
        .chain(l.reg.profiles.keys().cloned())
        .map(|n| {
            let v = file_for(&l.reg.resolve(&n), l.reg.rev, inline);
            (n, v)
        })
        .collect()
}

/// Inline data from the module that owns the piece (`<module>.<name>`).
pub fn inline_from(modules: &[Arc<dyn HubModule>], p: &'static PieceInfo) -> Option<Inline> {
    let mid = p.id.split('.').next()?;
    modules
        .iter()
        .find(|m| m.info().id == mid)
        .and_then(|m| m.context(p.id))
}

#[derive(Debug, Default, PartialEq)]
pub struct Stats {
    pub written: Vec<String>,
    pub removed: Vec<String>,
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn bytes(v: &Value) -> Vec<u8> {
    let mut b = serde_json::to_vec_pretty(v).unwrap_or_default();
    b.push(b'\n');
    b
}

/// Write the changed files of `files` into `dir`, remove the ones not in it.
pub fn write_dir(dir: &Path, files: &BTreeMap<String, Value>, now: u64) -> std::io::Result<Stats> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let mut st = Stats::default();
    for (name, content) in files {
        let path = dir.join(format!("{name}.json"));
        let old: Option<Value> = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        // same content (generated_at aside) → keep the file and its generated_at
        let unchanged = old.is_some_and(|mut o| {
            o.as_object_mut()
                .and_then(|m| m.remove("generated_at"))
                .is_some_and(|at| at.is_u64())
                && o == *content
        });
        if unchanged {
            continue;
        }
        let mut full = content.clone();
        full["generated_at"] = now.into();
        let tmp = dir.join(format!(".{name}.json.tmp-{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(&bytes(&full))?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &path)?;
        st.written.push(name.clone());
    }
    for e in fs::read_dir(dir)?.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let stale = match n.strip_suffix(".json") {
            Some(stem) => !files.contains_key(stem),
            None => n.starts_with('.') && n.contains(".json.tmp-"),
        };
        if stale && fs::remove_file(e.path()).is_ok() {
            st.removed.push(n);
        }
    }
    st.removed.sort();
    Ok(st)
}

pub struct Timing {
    pub debounce: Duration,
    pub tick: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            debounce: Duration::from_millis(500),
            tick: Duration::from_secs(30),
        }
    }
}

/// Current files, or `None` = don't touch the dir (registry invalid since start).
pub type Source = Box<dyn Fn() -> Option<BTreeMap<String, Value>> + Send>;

/// The publisher thread: publishes once, then on every trigger until the bus is dropped.
pub fn spawn(
    rx: mpsc::Receiver<Msg>,
    dir: PathBuf,
    source: Source,
    t: Timing,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("ctx-publisher".into())
        .spawn(move || {
            let publish = || {
                let Some(files) = source() else { return };
                match write_dir(&dir, &files, now_s()) {
                    Ok(s) if s.written.is_empty() && s.removed.is_empty() => {}
                    Ok(s) => eprintln!(
                        "context published: written {:?}, removed {:?}",
                        s.written, s.removed
                    ),
                    Err(e) => eprintln!("context publish failed ({}): {e}", dir.display()),
                }
            };
            publish();
            let mut next_tick = Instant::now() + t.tick;
            loop {
                let wait = next_tick.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(Msg::Registry) => {}
                    Ok(Msg::Notify(_)) => {
                        // debounce: a burst of events = one publish
                        let deadline = Instant::now() + t.debounce;
                        loop {
                            let w = deadline.saturating_duration_since(Instant::now());
                            match rx.recv_timeout(w) {
                                Ok(Msg::Registry) => break,
                                Ok(Msg::Notify(_)) => continue,
                                Err(mpsc::RecvTimeoutError::Timeout) => break,
                                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        next_tick = Instant::now() + t.tick;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                publish();
            }
        })
        .expect("spawn ctx-publisher")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::HubModule;
    use hub_core::modules::{Mode, ModuleInfo};
    use hub_core::profiles::{Registry, Store};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    const NOW: u64 = 1767132000;
    const CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts");

    fn loaded(reg: Registry) -> Loaded {
        Loaded {
            reg: Arc::new(reg),
            source: "file",
            load_error: None,
            publishable: true,
        }
    }

    fn no_inline(_: &'static PieceInfo) -> Option<Inline> {
        None
    }

    /// Generated files == `contracts/context/<case>/` (shared with the plugin tests).
    /// Regenerate on purpose with `HUB_WORK_SNAPSHOT_UPDATE=1`.
    fn snapshot(case: &str, l: &Loaded) {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("context");
        let st = write_dir(&out, &files(l, &no_inline), NOW).unwrap();
        let want = Path::new(CONTRACTS).join("context").join(case);
        if std::env::var("HUB_WORK_SNAPSHOT_UPDATE").as_deref() == Ok("1") {
            let _ = fs::remove_dir_all(&want);
            fs::create_dir_all(&want).unwrap();
            for n in &st.written {
                fs::copy(
                    out.join(format!("{n}.json")),
                    want.join(format!("{n}.json")),
                )
                .unwrap();
            }
        }
        let mut got: Vec<String> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        got.sort();
        let mut exp: Vec<String> = fs::read_dir(&want)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        exp.sort();
        assert_eq!(got, exp, "{case}: file set");
        for n in &got {
            assert_eq!(
                fs::read_to_string(out.join(n)).unwrap(),
                fs::read_to_string(want.join(n)).unwrap(),
                "{case}/{n}"
            );
            let mode = fs::metadata(out.join(n)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{n}");
        }
        let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    fn sample() -> Registry {
        Registry::parse(include_str!("../../../contracts/profiles.sample.toml")).unwrap()
    }

    #[test]
    fn snapshots_of_the_seed_and_a_sample_registry() {
        snapshot("seed", &loaded(Registry::seed()));
        snapshot("sample", &loaded(sample()));
    }

    #[test]
    fn writes_only_on_change_and_removes_unlisted_profiles() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("context");
        let l = loaded(sample());
        let st = write_dir(&out, &files(&l, &no_inline), NOW).unwrap();
        assert_eq!(st.written.len(), l.reg.profiles.len() + 1);
        let p = out.join("default.json");
        let before = (
            fs::read(&p).unwrap(),
            fs::metadata(&p).unwrap().modified().unwrap(),
        );
        std::thread::sleep(Duration::from_millis(20));
        // same content later: nothing written, generated_at and mtime stable
        let st = write_dir(&out, &files(&l, &no_inline), NOW + 30).unwrap();
        assert_eq!(st, Stats::default());
        let after = (
            fs::read(&p).unwrap(),
            fs::metadata(&p).unwrap().modified().unwrap(),
        );
        assert_eq!(before, after);
        // one profile changes, one disappears; strays are cleaned
        fs::write(out.join("ghost.json"), "{}").unwrap();
        fs::write(out.join(".x.json.tmp-1"), "{}").unwrap();
        fs::write(out.join("README"), "keep").unwrap();
        let mut reg = sample();
        reg.rev += 1;
        reg.profiles.remove("lean");
        let st = write_dir(&out, &files(&loaded(reg), &no_inline), NOW + 60).unwrap();
        // rev is in every file → all rewritten once
        assert_eq!(st.written.len(), l.reg.profiles.len());
        assert_eq!(st.removed, [".x.json.tmp-1", "ghost.json", "lean.json"]);
        assert!(out.join("README").exists());
        let v: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        assert_eq!(v["generated_at"], NOW + 60);
        assert_eq!(v["rev"], l.reg.rev + 1);
    }

    // ---- inline data path (codex.live plugs in here in 3b) --------------------------

    const FAKE_LIVE: PieceInfo = PieceInfo {
        id: "fake.live",
        default_mode: Mode::Always,
        source: PieceSource::Inline,
        budget: 200,
        max_age_s: Some(90),
    };
    static FAKE_INFO: ModuleInfo = ModuleInfo {
        id: "fake",
        title: "Fake",
        requires: &[],
        agent_facing: true,
        server: true,
        config_key: None,
        config_parse: None,
        tools: &[],
        pieces: &[FAKE_LIVE],
        section: "personal",
    };

    fn live() -> &'static PieceInfo {
        &FAKE_INFO.pieces[0]
    }

    struct Fake {
        data: Mutex<Option<Inline>>,
        calls: AtomicUsize,
    }

    impl HubModule for Fake {
        fn info(&self) -> &'static ModuleInfo {
            &FAKE_INFO
        }
        fn context(&self, piece: &str) -> Option<Inline> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(piece, "fake.live");
            self.data.lock().unwrap().clone()
        }
    }

    fn fake_res(mode: Mode) -> Resolved {
        Resolved {
            name: "personal".into(),
            listed: true,
            modules: vec!["fake".into()],
            pieces: vec![(live(), mode)],
        }
    }

    #[test]
    fn inline_data_only_for_enabled_pieces_of_listed_modules() {
        let fake = Arc::new(Fake {
            data: Mutex::new(Some(Inline {
                at: NOW - 5,
                data: json!({"approvals": [{"rid": "17"}]}),
            })),
            calls: AtomicUsize::new(0),
        });
        let mods: Vec<Arc<dyn HubModule>> = vec![fake.clone()];
        let inline = |p: &'static PieceInfo| inline_from(&mods, p);
        let v = file_for(&fake_res(Mode::Always), 4, &inline);
        assert_eq!(
            v,
            json!({"v": 1, "profile": "personal", "rev": 4, "modules": ["fake"], "pieces": [
                {"id": "fake.live", "mode": "always", "data_at": NOW - 5, "data": {"approvals": [{"rid": "17"}]}}
            ]})
        );
        // never → the module is not even asked
        let n = fake.calls.load(Ordering::SeqCst);
        let v = file_for(&fake_res(Mode::Never), 4, &inline);
        assert_eq!(v["pieces"][0], json!({"id": "fake.live", "mode": "never"}));
        assert_eq!(fake.calls.load(Ordering::SeqCst), n);
        // empty → piece listed without data
        *fake.data.lock().unwrap() = None;
        let v = file_for(&fake_res(Mode::Always), 4, &inline);
        assert_eq!(v["pieces"][0], json!({"id": "fake.live", "mode": "always"}));
        // the real registry: work/opencode pieces carry no data, the modules are never asked
        let work_only = file_for(&sample().resolve("default"), 1, &|_| panic!("asked"));
        assert!(work_only["pieces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("data").is_none()));
    }

    fn wait_for(mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn bus_notify_is_debounced_and_publishes_inline_data() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("context");
        let fake = Arc::new(Fake {
            data: Mutex::new(None),
            calls: AtomicUsize::new(0),
        });
        let runs = Arc::new(AtomicUsize::new(0));
        let (bus, rx) = ContextBus::new();
        let src: Source = {
            let mods: Vec<Arc<dyn HubModule>> = vec![fake.clone()];
            let runs = runs.clone();
            Box::new(move || {
                runs.fetch_add(1, Ordering::SeqCst);
                let inline = |p: &'static PieceInfo| inline_from(&mods, p);
                Some(BTreeMap::from([(
                    "personal".to_string(),
                    file_for(&fake_res(Mode::Always), 1, &inline),
                )]))
            })
        };
        let h = spawn(
            rx,
            out.clone(),
            src,
            Timing {
                debounce: Duration::from_millis(150),
                tick: Duration::from_secs(3600),
            },
        );
        let file = out.join("personal.json");
        assert!(wait_for(|| file.exists()), "initial publish");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        *fake.data.lock().unwrap() = Some(Inline {
            at: NOW,
            data: json!({"running": 1}),
        });
        for _ in 0..5 {
            bus.notify("fake");
        }
        assert!(wait_for(|| fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("\"running\": 1")));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(runs.load(Ordering::SeqCst), 2, "a burst = one publish");
        // a registry change publishes without the debounce
        bus.registry_changed();
        assert!(wait_for(|| runs.load(Ordering::SeqCst) == 3));
        drop(bus);
        h.join().unwrap();
    }

    #[test]
    fn tick_republishes_and_an_unpublishable_registry_leaves_files_alone() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("context");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("default.json"), "previous run").unwrap();
        // registry invalid since start → source says None → nothing touched
        let path = d.path().join("profiles.toml");
        fs::write(&path, "broken [").unwrap();
        let store = Arc::new(Store::open(&path));
        let runs = Arc::new(AtomicUsize::new(0));
        let (bus, rx) = ContextBus::new();
        let src: Source = {
            let store = store.clone();
            let runs = runs.clone();
            Box::new(move || {
                runs.fetch_add(1, Ordering::SeqCst);
                let l = store.get();
                l.publishable.then(|| files(&l, &no_inline))
            })
        };
        let h = spawn(
            rx,
            out.clone(),
            src,
            Timing {
                debounce: Duration::from_millis(10),
                tick: Duration::from_millis(50),
            },
        );
        assert!(wait_for(|| runs.load(Ordering::SeqCst) >= 3), "ticks");
        assert_eq!(
            fs::read_to_string(out.join("default.json")).unwrap(),
            "previous run"
        );
        // fixed by hand → reload → published
        fs::write(
            &path,
            include_str!("../../../contracts/profiles.sample.toml"),
        )
        .unwrap();
        assert_eq!(store.reload_if_changed(), Some(true));
        bus.registry_changed();
        assert!(wait_for(|| fs::read_to_string(out.join("default.json"))
            .unwrap_or_default()
            .contains("\"profile\": \"default\"")));
        drop(bus);
        h.join().unwrap();
    }
}
