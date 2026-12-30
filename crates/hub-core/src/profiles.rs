//! Profile registry (docs/architecture.md §3): which agent-facing modules and context
//! pieces each Hermes profile gets. Stored in `~/.config/hub-work/profiles.toml`
//! (hub-owned, hand edits allowed); validated against [`crate::modules::CATALOG`].
//!
//! ```toml
//! version = 1
//! rev = 4
//! [defaults]
//! modules = ["island"]
//! [profiles.default]
//! modules = ["work", "opencode", "island"]
//! [profiles.default.pieces]
//! "work.signing" = "never"            # or { mode = "never" }
//! ```
//!
//! Writes go through [`update`]: optimistic concurrency on `rev`, validation, a
//! `.bak-<ms>` copy of the previous file (last [`BACKUPS_KEEP`] kept) and an atomic
//! replace (tmp + fsync + rename, mode 0600) that keeps Raul's comments (`toml_edit`).
use crate::modules::{self, Mode, PieceInfo};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Pseudo profile name of `[defaults]` (API path, context file `_defaults.json`).
pub const DEFAULTS: &str = "_defaults";
pub const VERSION: i64 = 1;
pub const BACKUPS_KEEP: usize = 10;
/// Code seed (no file): today's legacy set for every profile (§3.3).
pub const SEED_MODULES: &[&str] = &["work", "opencode", "island"];

/// A registry error with a stable `code` (API `{error, code}`); `msg` is final Spanish text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileError {
    pub code: &'static str,
    pub msg: String,
}

impl ProfileError {
    pub fn new(code: &'static str, msg: impl Into<String>) -> Self {
        ProfileError {
            code,
            msg: msg.into(),
        }
    }
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.msg)
    }
}

impl std::error::Error for ProfileError {}

type Res<T> = Result<T, ProfileError>;

fn bad_format(msg: impl Into<String>) -> ProfileError {
    ProfileError::new("bad_format", msg)
}

/// What one profile (or `[defaults]`) lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileSpec {
    /// ordered: render order of pieces and of signatures in the tools line
    pub modules: Vec<String>,
    /// overrides; an omitted piece uses its catalog `default_mode`
    pub pieces: BTreeMap<String, Mode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    pub rev: u64,
    pub defaults: ProfileSpec,
    pub profiles: BTreeMap<String, ProfileSpec>,
}

/// A profile as the plugin sees it: modules + every piece of them with its effective mode.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub name: String,
    /// false = not in `[profiles]`, served from `defaults`
    pub listed: bool,
    pub modules: Vec<String>,
    pub pieces: Vec<(&'static PieceInfo, Mode)>,
}

impl Resolved {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "listed": self.listed,
            "modules": self.modules,
            "pieces": self.pieces.iter().map(|(p, m)| json!({"id": p.id, "mode": m.as_str()})).collect::<Vec<_>>(),
        })
    }
}

/// `[A-Za-z0-9_-]{1,64}`, not starting with `_` (same alphabet as the island files).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn check_name(name: &str) -> Res<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(ProfileError::new(
            "bad_profile_name",
            format!("nombre de perfil inválido «{name}»: [A-Za-z0-9_-], 1-64, sin «_» inicial"),
        ))
    }
}

fn parse_mode(piece: &str, v: &toml::Value) -> Res<Mode> {
    let bad = |what: String| {
        ProfileError::new(
            "bad_mode",
            format!("modo de «{piece}» inválido ({what}): usa \"always\" o \"never\""),
        )
    };
    let s = match v {
        toml::Value::String(s) => s.as_str(),
        toml::Value::Table(t) => {
            if let Some(k) = t.keys().find(|k| *k != "mode") {
                return Err(bad(format!("clave desconocida «{k}»")));
            }
            match t.get("mode") {
                Some(toml::Value::String(s)) => s.as_str(),
                _ => return Err(bad("falta mode".into())),
            }
        }
        other => return Err(bad(other.to_string())),
    };
    Mode::parse(s).ok_or_else(|| bad(format!("«{s}»")))
}

impl ProfileSpec {
    /// From a TOML table (file) or the JSON body of `PUT /api/profiles/{name}`.
    pub fn from_toml(what: &str, v: &toml::Value) -> Res<Self> {
        let t = v
            .as_table()
            .ok_or_else(|| bad_format(format!("{what}: se esperaba una tabla")))?;
        if let Some(k) = t.keys().find(|k| *k != "modules" && *k != "pieces") {
            return Err(bad_format(format!("{what}: campo desconocido «{k}»")));
        }
        let modules = match t.get("modules") {
            Some(toml::Value::Array(a)) => a
                .iter()
                .map(|m| {
                    m.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| bad_format(format!("{what}: modules debe ser texto")))
                })
                .collect::<Res<Vec<_>>>()?,
            Some(_) => return Err(bad_format(format!("{what}: modules debe ser una lista"))),
            None => return Err(bad_format(format!("{what}: falta modules"))),
        };
        let mut pieces = BTreeMap::new();
        match t.get("pieces") {
            None => {}
            Some(toml::Value::Table(p)) => {
                for (id, m) in p {
                    pieces.insert(id.clone(), parse_mode(id, m)?);
                }
            }
            Some(_) => return Err(bad_format(format!("{what}: pieces debe ser una tabla"))),
        }
        Ok(ProfileSpec { modules, pieces })
    }

    pub fn from_json(what: &str, v: &Value) -> Res<Self> {
        let t = toml::Value::try_from(v)
            .map_err(|e| bad_format(format!("{what}: cuerpo inválido: {e}")))?;
        Self::from_toml(what, &t)
    }

    /// Catalog checks (§3.5), same for API writes and hand edits.
    pub fn validate(&self, what: &str) -> Res<()> {
        let mut seen = BTreeSet::new();
        for id in &self.modules {
            match modules::get(id) {
                Some(m) if m.agent_facing => {}
                _ => {
                    return Err(ProfileError::new(
                        "unknown_module",
                        format!("{what}: módulo desconocido o sin parte para agentes «{id}»"),
                    ))
                }
            }
            if !seen.insert(id.as_str()) {
                return Err(ProfileError::new(
                    "duplicate_module",
                    format!("{what}: el módulo «{id}» aparece dos veces"),
                ));
            }
        }
        for id in &self.modules {
            for r in modules::get(id).map(|m| m.requires).unwrap_or_default() {
                if !seen.contains(r) {
                    return Err(ProfileError::new(
                        "module_requires",
                        format!("{what}: «{id}» necesita «{r}» en el mismo perfil"),
                    ));
                }
            }
        }
        for id in self.pieces.keys() {
            let Some((m, _)) = modules::piece(id) else {
                return Err(ProfileError::new(
                    "unknown_piece",
                    format!("{what}: pieza de contexto desconocida «{id}»"),
                ));
            };
            if !seen.contains(m.id) {
                return Err(ProfileError::new(
                    "piece_module_disabled",
                    format!(
                        "{what}: la pieza «{id}» es del módulo «{}», que no está en modules",
                        m.id
                    ),
                ));
            }
        }
        Ok(())
    }

    fn to_json(&self) -> Value {
        let pieces: Map<String, Value> = self
            .pieces
            .iter()
            .map(|(k, m)| (k.clone(), Value::from(m.as_str())))
            .collect();
        json!({ "modules": self.modules, "pieces": pieces })
    }
}

impl Registry {
    /// In-memory registry when the file is missing: every profile gets the legacy set.
    pub fn seed() -> Self {
        Registry {
            rev: 0,
            defaults: ProfileSpec {
                modules: SEED_MODULES.iter().map(|s| s.to_string()).collect(),
                pieces: BTreeMap::new(),
            },
            profiles: BTreeMap::new(),
        }
    }

    /// Parse + validate (v1 rejects unknown keys, so a v2 file is never half-applied).
    pub fn parse(text: &str) -> Res<Self> {
        let v: toml::Table = toml::from_str(text).map_err(|e| bad_format(format!("TOML: {e}")))?;
        if let Some(k) = v
            .keys()
            .find(|k| !["version", "rev", "defaults", "profiles"].contains(&k.as_str()))
        {
            return Err(bad_format(format!("campo desconocido «{k}»")));
        }
        match v.get("version") {
            None => {}
            Some(toml::Value::Integer(VERSION)) => {}
            Some(other) => {
                return Err(bad_format(format!(
                    "versión no soportada {other} (este binario entiende {VERSION})"
                )))
            }
        }
        let rev = match v.get("rev") {
            None => 0,
            Some(toml::Value::Integer(n)) if *n >= 0 => *n as u64,
            Some(other) => return Err(bad_format(format!("rev inválido {other}"))),
        };
        // no [defaults] = unlisted profiles get nothing (fail closed)
        let defaults = match v.get("defaults") {
            None => ProfileSpec::default(),
            Some(d) => ProfileSpec::from_toml("defaults", d)?,
        };
        let mut profiles = BTreeMap::new();
        match v.get("profiles") {
            None => {}
            Some(toml::Value::Table(t)) => {
                for (name, spec) in t {
                    check_name(name)?;
                    profiles.insert(
                        name.clone(),
                        ProfileSpec::from_toml(&format!("profiles.{name}"), spec)?,
                    );
                }
            }
            Some(_) => return Err(bad_format("profiles debe ser una tabla")),
        }
        let reg = Registry {
            rev,
            defaults,
            profiles,
        };
        reg.validate()?;
        Ok(reg)
    }

    pub fn validate(&self) -> Res<()> {
        self.defaults.validate("defaults")?;
        for (name, spec) in &self.profiles {
            check_name(name)?;
            spec.validate(&format!("profiles.{name}"))?;
        }
        Ok(())
    }

    /// The spec a profile gets and whether it is listed (`_defaults` = the defaults).
    pub fn spec(&self, name: &str) -> (&ProfileSpec, bool) {
        match self.profiles.get(name) {
            Some(s) => (s, true),
            None => (&self.defaults, false),
        }
    }

    pub fn resolve(&self, name: &str) -> Resolved {
        let (spec, listed) = self.spec(name);
        let pieces = spec
            .modules
            .iter()
            .filter_map(|id| modules::get(id))
            .flat_map(|m| m.pieces.iter())
            .map(|p| (p, spec.pieces.get(p.id).copied().unwrap_or(p.default_mode)))
            .collect();
        Resolved {
            name: name.to_string(),
            listed,
            modules: spec.modules.clone(),
            pieces,
        }
    }

    /// Raw form (fixture `contracts/profiles.seed.json`, debugging).
    pub fn to_json(&self) -> Value {
        let profiles: Map<String, Value> = self
            .profiles
            .iter()
            .map(|(k, s)| (k.clone(), s.to_json()))
            .collect();
        json!({
            "version": VERSION,
            "rev": self.rev,
            "defaults": self.defaults.to_json(),
            "profiles": profiles,
        })
    }

    /// File text: edits `existing` in place (comments and layout kept) or starts a new file.
    pub fn render(&self, existing: Option<&str>) -> String {
        use toml_edit::{value, DocumentMut, Item, Table};
        let mut doc = existing
            .and_then(|t| t.parse::<DocumentMut>().ok())
            .unwrap_or_else(|| {
                let mut d = DocumentMut::new();
                d.decor_mut().set_prefix(
                    "# hub-work profile registry: modules and context pieces per Hermes profile.\n\
                     # Hub-owned (web) — hand edits are fine; an invalid edit is reported and ignored.\n",
                );
                d
            });
        doc["version"] = value(VERSION);
        doc["rev"] = value(self.rev as i64);
        if !doc.contains_table("defaults") {
            doc.insert("defaults", Item::Table(Table::new()));
        }
        if let Some(t) = doc["defaults"].as_table_mut() {
            write_spec(t, &self.defaults);
        }
        if !doc.contains_table("profiles") {
            let mut t = Table::new();
            t.set_implicit(true);
            doc.insert("profiles", Item::Table(t));
        }
        if let Some(all) = doc["profiles"].as_table_mut() {
            let stale: Vec<String> = all
                .iter()
                .map(|(k, _)| k.to_string())
                .filter(|k| !self.profiles.contains_key(k))
                .collect();
            for k in stale {
                all.remove(&k);
            }
            for (name, spec) in &self.profiles {
                if !all.contains_table(name) {
                    all.insert(name, Item::Table(Table::new()));
                }
                if let Some(t) = all[name.as_str()].as_table_mut() {
                    write_spec(t, spec);
                }
            }
        }
        doc.to_string()
    }
}

/// Update one table in place: untouched values keep their bytes (and trailing comments).
fn write_spec(t: &mut toml_edit::Table, spec: &ProfileSpec) {
    use toml_edit::{value, Array, Item, Table};
    let same_modules = t
        .get("modules")
        .and_then(|i| i.as_array())
        .is_some_and(|a| {
            a.iter().map(|v| v.as_str()).collect::<Vec<_>>()
                == spec
                    .modules
                    .iter()
                    .map(|s| Some(s.as_str()))
                    .collect::<Vec<_>>()
        });
    if !same_modules {
        t.insert("modules", value(Array::from_iter(spec.modules.iter())));
    }
    if spec.pieces.is_empty() {
        t.remove("pieces");
        return;
    }
    if !t.contains_table("pieces") {
        t.insert("pieces", Item::Table(Table::new()));
    }
    let Some(p) = t["pieces"].as_table_mut() else {
        return;
    };
    let stale: Vec<String> = p
        .iter()
        .map(|(k, _)| k.to_string())
        .filter(|k| !spec.pieces.contains_key(k))
        .collect();
    for k in stale {
        p.remove(&k);
    }
    for (id, mode) in &spec.pieces {
        let current = p.get(id).and_then(|i| {
            let s = i.as_str().or_else(|| {
                i.as_inline_table()
                    .and_then(|t| t.get("mode"))
                    .and_then(|v| v.as_str())
            })?;
            Mode::parse(s)
        });
        if current != Some(*mode) {
            p.insert(id, value(mode.as_str()));
        }
    }
}

/// The file: `Ok(None)` = missing (the caller uses the seed).
pub fn load(path: &Path) -> Res<Option<Registry>> {
    match fs::read_to_string(path) {
        Ok(text) => Registry::parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ProfileError::new(
            "io",
            format!("no se pudo leer {}: {e}", path.display()),
        )),
    }
}

/// Optimistic write: `if_match` must equal the rev on disk (seed = 0). `f` edits a copy;
/// the result is validated, `rev` bumped, the old file backed up and replaced atomically.
pub fn update(
    path: &Path,
    if_match: u64,
    f: impl FnOnce(&mut Registry) -> Res<()>,
) -> Res<Registry> {
    let existing = match fs::read_to_string(path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(ProfileError::new("io", format!("{}: {e}", path.display()))),
    };
    let current = match &existing {
        None => Registry::seed(),
        Some(t) => Registry::parse(t).map_err(|e| {
            ProfileError::new(
                "file_invalid",
                format!(
                    "profiles.toml tiene un error ({}): corrígelo a mano o restaura un .bak antes de editar desde el hub",
                    e.msg
                ),
            )
        })?,
    };
    if current.rev != if_match {
        return Err(ProfileError::new(
            "rev_conflict",
            format!(
                "el registro cambió (rev {} ≠ {if_match}): recarga y vuelve a intentar",
                current.rev
            ),
        ));
    }
    let mut next = current.clone();
    f(&mut next)?;
    next.validate()?;
    next.rev = current.rev + 1;
    let text = next.render(existing.as_deref());
    // what we write must read back as what we validated
    debug_assert_eq!(Registry::parse(&text).as_ref(), Ok(&next));
    save(path, &text, existing.is_some()).map_err(|e| {
        ProfileError::new(
            "io",
            format!("no se pudo escribir {}: {e:#}", path.display()),
        )
    })?;
    Ok(next)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// `.bak-<ms>` of the current file (when there is one), then tmp + fsync + rename (0600).
fn save(path: &Path, text: &str, backup: bool) -> anyhow::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow::anyhow!("bad path"))?;
    if backup {
        let mut ms = now_ms();
        let mut bak = dir.join(format!("{name}.bak-{ms}"));
        while bak.exists() {
            ms += 1;
            bak = dir.join(format!("{name}.bak-{ms}"));
        }
        fs::copy(path, &bak)?;
        fs::set_permissions(&bak, fs::Permissions::from_mode(0o600))?;
        prune_backups(dir, name, BACKUPS_KEEP);
    }
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Backups of `name` in `dir`, oldest first.
pub fn backups(dir: &Path, name: &str) -> Vec<PathBuf> {
    let prefix = format!("{name}.bak-");
    let mut v: Vec<(u128, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_str()?.to_string();
            let ms = n.strip_prefix(&prefix)?.parse::<u128>().ok()?;
            Some((ms, e.path()))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, p)| p).collect()
}

fn prune_backups(dir: &Path, name: &str, keep: usize) {
    let all = backups(dir, name);
    if all.len() > keep {
        for p in &all[..all.len() - keep] {
            let _ = fs::remove_file(p);
        }
    }
}

/// The registry a running hub serves (§3.2): what the file said last time it was valid.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub reg: Arc<Registry>,
    /// `"file"` | `"seed"` (no file at start)
    pub source: &'static str,
    /// the file is invalid (or vanished): `reg` is the last good one
    pub load_error: Option<String>,
    /// false only when the file was invalid at start (no good registry yet): the
    /// publisher then leaves the context files of the previous run alone instead of
    /// publishing the legacy seed to every profile
    pub publishable: bool,
}

type Sig = Option<(SystemTime, u64)>;

fn sig(path: &Path) -> Sig {
    fs::metadata(path)
        .ok()
        .map(|m| (m.modified().unwrap_or(UNIX_EPOCH), m.len()))
}

/// Thread-safe holder of [`Loaded`] for hub-server: hot reload on mtime/size change and
/// serialized API writes.
pub struct Store {
    path: PathBuf,
    inner: RwLock<(Loaded, Sig)>,
    write: Mutex<()>,
}

impl Store {
    pub fn open(path: &Path) -> Store {
        let s = sig(path);
        let loaded = match load(path) {
            Ok(Some(reg)) => Loaded {
                reg: Arc::new(reg),
                source: "file",
                load_error: None,
                publishable: true,
            },
            Ok(None) => Loaded {
                reg: Arc::new(Registry::seed()),
                source: "seed",
                load_error: None,
                publishable: true,
            },
            Err(e) => Loaded {
                reg: Arc::new(Registry::seed()),
                source: "seed",
                load_error: Some(e.msg),
                publishable: false,
            },
        };
        Store {
            path: path.to_path_buf(),
            inner: RwLock::new((loaded, s)),
            write: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self) -> Loaded {
        self.inner
            .read()
            .map(|g| g.0.clone())
            .unwrap_or_else(|p| p.into_inner().0.clone())
    }

    /// Re-read the file when its mtime/size changed. `Some(true)` = the registry changed
    /// (republish), `Some(false)` = re-read with no effect, `None` = untouched. An invalid
    /// or vanished file keeps the old registry and sets `load_error`.
    pub fn reload_if_changed(&self) -> Option<bool> {
        let _w = self.write.lock().unwrap_or_else(|p| p.into_inner());
        let now = sig(&self.path);
        let mut g = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if now == g.1 {
            return None;
        }
        g.1 = now;
        let prev = g.0.clone();
        match load(&self.path) {
            Ok(Some(reg)) => {
                let changed = *prev.reg != reg || !prev.publishable || prev.source != "file";
                g.0 = Loaded {
                    reg: Arc::new(reg),
                    source: "file",
                    load_error: None,
                    publishable: true,
                };
                Some(changed)
            }
            Ok(None) => {
                g.0.load_error = Some(
                    "profiles.toml ya no existe: se mantiene el último registro válido".into(),
                );
                Some(false)
            }
            Err(e) => {
                g.0.load_error = Some(e.msg);
                Some(false)
            }
        }
    }

    /// API write ([`update`]) and adopt the result right away.
    pub fn update(&self, if_match: u64, f: impl FnOnce(&mut Registry) -> Res<()>) -> Res<Registry> {
        let _w = self.write.lock().unwrap_or_else(|p| p.into_inner());
        let next = update(&self.path, if_match, f)?;
        let mut g = self.inner.write().unwrap_or_else(|p| p.into_inner());
        g.0 = Loaded {
            reg: Arc::new(next.clone()),
            source: "file",
            load_error: None,
            publishable: true,
        };
        g.1 = sig(&self.path);
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn code(text: &str) -> &'static str {
        Registry::parse(text).unwrap_err().code
    }

    const SAMPLE: &str = r#"# Raul's registry — keep this comment
version = 1
rev = 3

[defaults]                 # unlisted profiles
modules = ["island"]

# work profiles
[profiles.default]
modules = ["work", "opencode", "island"]

[profiles.reviewer]
modules = ["work", "opencode", "island"]  # same as default
[profiles.reviewer.pieces]
"work.signing" = { mode = "never" }
"#;

    #[test]
    fn seed_matches_the_shared_fixture() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../contracts/profiles.seed.json")).unwrap();
        assert_eq!(Registry::seed().to_json(), fixture);
        assert_eq!(Registry::seed().validate(), Ok(()));
        // the seed is exactly the legacy set, for any profile
        let r = Registry::seed().resolve("anything");
        assert!(!r.listed);
        assert_eq!(r.modules, ["work", "opencode", "island"]);
        let ids: Vec<_> = r.pieces.iter().map(|(p, m)| (p.id, *m)).collect();
        assert_eq!(
            ids,
            [
                ("work.active", Mode::Always),
                ("work.signing", Mode::Always),
                ("work.tools", Mode::Always),
                ("opencode.tools", Mode::Always)
            ]
        );
    }

    #[test]
    fn parses_short_and_table_forms() {
        let r = Registry::parse(SAMPLE).unwrap();
        assert_eq!(r.rev, 3);
        assert_eq!(r.defaults.modules, ["island"]);
        assert_eq!(r.profiles["reviewer"].pieces["work.signing"], Mode::Never);
        let short = SAMPLE.replace("{ mode = \"never\" }", "\"never\"");
        assert_eq!(Registry::parse(&short).unwrap(), r);
        let res = r.resolve("reviewer");
        assert!(res.listed);
        assert_eq!(res.pieces[1].0.id, "work.signing");
        assert_eq!(res.pieces[1].1, Mode::Never);
        assert_eq!(
            res.to_json()["pieces"][1],
            json!({"id": "work.signing", "mode": "never"})
        );
        // unlisted → defaults (island: no pieces)
        let u = r.resolve("someone");
        assert!(!u.listed && u.modules == ["island"] && u.pieces.is_empty());
        // version/rev optional; no [defaults] = nothing for unlisted profiles
        let min = Registry::parse("[profiles.a]\nmodules = []\n").unwrap();
        assert_eq!(min.rev, 0);
        assert!(min.defaults.modules.is_empty());
    }

    #[test]
    fn every_validation_code() {
        let p = |body: &str| format!("[profiles.p]\n{body}\n");
        assert_eq!(code(&p("modules = [\"nope\"]")), "unknown_module");
        // not agent-facing → not allowed in a profile
        assert_eq!(code(&p("modules = [\"pizarra\"]")), "unknown_module");
        assert_eq!(code(&p("modules = [\"opencode\"]")), "module_requires");
        assert_eq!(
            code(&p("modules = [\"work\", \"work\"]")),
            "duplicate_module"
        );
        assert_eq!(
            code(&p(
                "modules = [\"work\"]\npieces = { \"work.nope\" = \"always\" }"
            )),
            "unknown_piece"
        );
        assert_eq!(
            code(&p(
                "modules = [\"island\"]\npieces = { \"work.active\" = \"always\" }"
            )),
            "piece_module_disabled"
        );
        assert_eq!(
            code(&p(
                "modules = [\"work\"]\npieces = { \"work.active\" = \"sometimes\" }"
            )),
            "bad_mode"
        );
        // v2 rule modes are rejected by a v1 parser, never half-applied
        assert_eq!(
            code(&p("modules = [\"work\"]\npieces = { \"work.active\" = { mode = \"when\", when = \"x\" } }")),
            "bad_mode"
        );
        assert_eq!(code("[profiles._x]\nmodules = []\n"), "bad_profile_name");
        assert_eq!(
            code("[profiles.\"a/b\"]\nmodules = []\n"),
            "bad_profile_name"
        );
        assert_eq!(
            code(&format!("[profiles.{}]\nmodules = []\n", "a".repeat(65))),
            "bad_profile_name"
        );
        assert_eq!(code("[defaults]\nmodules = [\"nope\"]\n"), "unknown_module");
        // structure
        assert_eq!(code("version = 2\n"), "bad_format");
        assert_eq!(code("extra = 1\n"), "bad_format");
        assert_eq!(code("[profiles.p]\nmodules = \"work\"\n"), "bad_format");
        assert_eq!(code("[profiles.p]\npieces = {}\n"), "bad_format");
        assert_eq!(code("[profiles.p]\nmodules = []\nx = 1\n"), "bad_format");
        assert_eq!(code("rev = -1\n"), "bad_format");
        assert_eq!(code("not toml ["), "bad_format");
        // the API body goes through the same checks
        let e = ProfileSpec::from_json("p", &json!({"modules": ["opencode"]}))
            .unwrap()
            .validate("p")
            .unwrap_err();
        assert_eq!(e.code, "module_requires");
        assert_eq!(
            ProfileSpec::from_json("p", &json!({"modules": [1]}))
                .unwrap_err()
                .code,
            "bad_format"
        );
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn update_keeps_comments_and_bumps_rev() {
        let d = tmp();
        let path = d.path().join("profiles.toml");
        fs::write(&path, SAMPLE).unwrap();
        let next = update(&path, 3, |r| {
            r.profiles.insert(
                "personal".into(),
                ProfileSpec {
                    modules: vec!["island".into()],
                    pieces: BTreeMap::new(),
                },
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(next.rev, 4);
        let text = fs::read_to_string(&path).unwrap();
        for keep in [
            "# Raul's registry — keep this comment",
            "# unlisted profiles",
            "# work profiles",
            "# same as default",
            "\"work.signing\" = { mode = \"never\" }",
        ] {
            assert!(text.contains(keep), "lost {keep:?}:\n{text}");
        }
        assert!(text.contains("rev = 4"), "{text}");
        assert!(text.contains("[profiles.personal]"), "{text}");
        assert_eq!(load(&path).unwrap().unwrap(), next);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // the previous bytes are in the backup
        let baks = backups(d.path(), "profiles.toml");
        assert_eq!(baks.len(), 1);
        assert_eq!(fs::read_to_string(&baks[0]).unwrap(), SAMPLE);
        assert_eq!(
            fs::metadata(&baks[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // piece edits: change one, drop the table when empty
        let n = update(&path, 4, |r| {
            let p = r.profiles.get_mut("reviewer").unwrap();
            p.pieces.insert("work.signing".into(), Mode::Always);
            Ok(())
        })
        .unwrap();
        assert_eq!(n.profiles["reviewer"].pieces["work.signing"], Mode::Always);
        let n = update(&path, 5, |r| {
            r.profiles.get_mut("reviewer").unwrap().pieces.clear();
            r.profiles.remove("personal");
            Ok(())
        })
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("pieces") && !text.contains("personal"),
            "{text}"
        );
        assert!(text.contains("# same as default"), "{text}");
        assert_eq!(load(&path).unwrap().unwrap(), n);
        // no stray temp files
        let names: Vec<String> = fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| !n.contains(".tmp-")), "{names:?}");
    }

    #[test]
    fn first_write_materializes_the_seed() {
        let d = tmp();
        let path = d.path().join("sub/profiles.toml");
        assert_eq!(load(&path).unwrap(), None);
        let r = update(&path, 0, |r| {
            r.defaults.modules = vec!["island".into()];
            Ok(())
        })
        .unwrap();
        assert_eq!(r.rev, 1);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# hub-work profile registry"), "{text}");
        assert_eq!(load(&path).unwrap().unwrap(), r);
        assert!(backups(path.parent().unwrap(), "profiles.toml").is_empty());
    }

    #[test]
    fn conflicts_invalid_files_and_validation_leave_the_file_alone() {
        let d = tmp();
        let path = d.path().join("profiles.toml");
        fs::write(&path, SAMPLE).unwrap();
        assert_eq!(
            update(&path, 2, |_| Ok(())).unwrap_err().code,
            "rev_conflict"
        );
        let e = update(&path, 3, |r| {
            r.defaults.modules = vec!["opencode".into()];
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e.code, "module_requires");
        assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE);
        assert!(backups(d.path(), "profiles.toml").is_empty());
        fs::write(&path, "[profiles.x]\nmodules = [\"nope\"]\n").unwrap();
        assert_eq!(
            update(&path, 0, |_| Ok(())).unwrap_err().code,
            "file_invalid"
        );
    }

    #[test]
    fn keeps_the_last_ten_backups() {
        let d = tmp();
        let path = d.path().join("profiles.toml");
        fs::write(&path, SAMPLE).unwrap();
        for rev in 3..15 {
            update(&path, rev, |_| Ok(())).unwrap();
        }
        let baks = backups(d.path(), "profiles.toml");
        assert_eq!(baks.len(), BACKUPS_KEEP);
        // the newest backup holds the previous rev
        let last = fs::read_to_string(baks.last().unwrap()).unwrap();
        assert!(last.contains("rev = 14"), "{last}");
        assert_eq!(load(&path).unwrap().unwrap().rev, 15);
    }

    #[test]
    fn store_hot_reload_keeps_the_last_good_registry() {
        let d = tmp();
        let path = d.path().join("profiles.toml");
        // missing at start → seed, publishable
        let s = Store::open(&path);
        let l = s.get();
        assert_eq!((l.source, l.publishable, l.reg.rev), ("seed", true, 0));
        assert_eq!(s.reload_if_changed(), None);
        // hand-written file → adopted
        fs::write(&path, SAMPLE).unwrap();
        assert_eq!(s.reload_if_changed(), Some(true));
        assert_eq!((s.get().source, s.get().reg.rev), ("file", 3));
        assert_eq!(s.reload_if_changed(), None);
        // invalid hand edit → old registry kept, load_error exposed
        fs::write(&path, "[profiles.x]\nmodules = [\"opencode\"]\n").unwrap();
        assert_eq!(s.reload_if_changed(), Some(false));
        let l = s.get();
        assert_eq!(l.reg.rev, 3);
        assert!(l.load_error.as_deref().unwrap().contains("necesita"));
        // API writes refuse to build on an invalid file
        assert_eq!(s.update(3, |_| Ok(())).unwrap_err().code, "file_invalid");
        // fixed → adopted, error cleared
        fs::write(&path, SAMPLE.replace("rev = 3", "rev = 7")).unwrap();
        assert_eq!(s.reload_if_changed(), Some(true));
        assert_eq!((s.get().reg.rev, s.get().load_error), (7, None));
        // an API write is adopted without waiting for the reload loop
        s.update(7, |r| {
            r.defaults.modules.clear();
            Ok(())
        })
        .unwrap();
        assert_eq!(s.get().reg.rev, 8);
        assert_eq!(s.reload_if_changed(), None);
        // a vanished file keeps the last good registry
        fs::remove_file(&path).unwrap();
        assert_eq!(s.reload_if_changed(), Some(false));
        assert_eq!(s.get().reg.rev, 8);
        assert!(s.get().load_error.is_some());
        // invalid at start: seed served but NOT publishable
        fs::write(&path, "garbage [").unwrap();
        let s = Store::open(&path);
        assert!(!s.get().publishable && s.get().load_error.is_some());
    }
}
