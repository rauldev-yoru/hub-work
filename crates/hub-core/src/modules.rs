//! Module catalog (docs/architecture.md §2.1): pure data, so `hw`, the profile
//! registry validator and tests see every module without starting anything.
//! Behaviour lives in hub-server (`crates/hub-server/src/modules/`); a test there
//! keeps its `build()` list and this catalog in step.
use crate::config::ConfigParse;

/// Where the plugin gets a context piece's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceSource {
    /// a file the hub writes in its state dir (e.g. `active.json`)
    StateFile(&'static str),
    /// data embedded in the profile's context file by the publisher
    Inline,
    /// produced by the plugin itself (tool signatures)
    Plugin,
}

impl PieceSource {
    /// Name used in the context files and `/api/modules`.
    pub fn as_str(self) -> &'static str {
        match self {
            PieceSource::StateFile(_) => "state_file",
            PieceSource::Inline => "inline",
            PieceSource::Plugin => "plugin",
        }
    }
}

/// v1 piece modes; v2 adds rule-based modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Always,
    Never,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Always => "always",
            Mode::Never => "never",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "always" => Some(Mode::Always),
            "never" => Some(Mode::Never),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct PieceInfo {
    /// `"<module>.<name>"`, e.g. `"work.active"`
    pub id: &'static str,
    pub default_mode: Mode,
    pub source: PieceSource,
    /// max chars of the rendered line (tools pieces: per tool signature)
    pub budget: usize,
    /// `Inline` data older than this is dropped
    pub max_age_s: Option<u32>,
}

#[derive(Debug)]
pub struct ModuleInfo {
    pub id: &'static str,
    pub title: &'static str,
    /// modules this one needs in the same profile (opencode → work)
    pub requires: &'static [&'static str],
    /// has tools / pieces / hooks → may appear in a profile
    pub agent_facing: bool,
    /// has a hub-server part (`modules::build()`); false = plugin-only (island)
    pub server: bool,
    /// TOML section it owns in config.toml
    pub config_key: Option<&'static str>,
    /// parser of that section when the module claims it (two-phase parse); `None` =
    /// the section is a typed field of the core `Config` (today: every module)
    pub config_parse: Option<ConfigParse>,
    /// plugin tool names (catalog + validation; = plugin.yaml `provides_tools`)
    pub tools: &'static [&'static str],
    pub pieces: &'static [PieceInfo],
    /// web section: `"trabajo"` | `"personal"` | `"sistema"`
    pub section: &'static str,
}

const fn tools_piece(id: &'static str) -> PieceInfo {
    PieceInfo {
        id,
        default_mode: Mode::Always,
        source: PieceSource::Plugin,
        budget: 120,
        max_age_s: None,
    }
}

/// Worktrees, validation, change sets, "Actualizar main", unlock, activity, AI labels.
pub const WORK: ModuleInfo = ModuleInfo {
    id: "work",
    title: "Worktrees",
    requires: &[],
    agent_facing: true,
    server: true,
    // core keys (projects, wsl_host, ...) stay top-level; the module owns [ai] (labels)
    config_key: Some("ai"),
    config_parse: None,
    tools: &[
        "hw_status",
        "hw_use",
        "hw_new",
        "hw_sync",
        "hw_rm",
        "hw_validate",
        "hw_report",
        "hw_capture",
        "hw_changeset",
        "hw_promote",
        "hw_open_pc",
        "hw_activity",
    ],
    pieces: &[
        PieceInfo {
            id: "work.active",
            default_mode: Mode::Always,
            source: PieceSource::StateFile("active.json"),
            budget: 800,
            max_age_s: None,
        },
        PieceInfo {
            id: "work.signing",
            default_mode: Mode::Always,
            source: PieceSource::StateFile("unlock_status.json"),
            budget: 400,
            max_age_s: None,
        },
        tools_piece("work.tools"),
    ],
    section: "trabajo",
};

pub const OPENCODE: ModuleInfo = ModuleInfo {
    id: "opencode",
    title: "OpenCode",
    requires: &["work"],
    agent_facing: true,
    server: true,
    config_key: Some("opencode"),
    config_parse: None,
    tools: &[
        "oc_status",
        "oc_sessions",
        "oc_new",
        "oc_prompt",
        "oc_messages",
        "oc_permissions",
        "oc_reply",
        "oc_interrupt",
        "oc_diff",
        "oc_open_pc",
    ],
    pieces: &[tools_piece("opencode.tools")],
    section: "trabajo",
};

/// Personal profile: the Codex desktop app through `/api/codex/*` (`cx_*` tools, the
/// `codex.live` line with pending approvals and running turns).
pub const CODEX: ModuleInfo = ModuleInfo {
    id: "codex",
    title: "Codex",
    requires: &[],
    agent_facing: true,
    server: true,
    config_key: Some("codex"),
    config_parse: None,
    tools: &[
        "cx_status",
        "cx_threads",
        "cx_new",
        "cx_prompt",
        "cx_wait",
        "cx_messages",
        "cx_approvals",
        "cx_reply",
        "cx_interrupt",
        "cx_diff",
        "cx_focus",
        "cx_usage",
    ],
    pieces: &[
        PieceInfo {
            id: "codex.live",
            default_mode: Mode::Always,
            source: PieceSource::Inline,
            budget: 700,
            max_age_s: Some(90),
        },
        tools_piece("codex.tools"),
    ],
    section: "personal",
};

/// Plugin-only: "agent waiting on Raul" hooks for the Shima island.
pub const ISLAND: ModuleInfo = ModuleInfo {
    id: "island",
    title: "Isla",
    requires: &[],
    agent_facing: true,
    server: false,
    config_key: None,
    config_parse: None,
    tools: &[],
    pieces: &[],
    section: "sistema",
};

pub const PIZARRA: ModuleInfo = ModuleInfo {
    id: "pizarra",
    title: "Pizarra",
    requires: &[],
    agent_facing: false,
    server: true,
    config_key: Some("pizarra"),
    config_parse: None,
    tools: &[],
    pieces: &[],
    section: "sistema",
};

pub const ZELLIJ: ModuleInfo = ModuleInfo {
    id: "zellij",
    title: "Zellij",
    requires: &[],
    agent_facing: false,
    server: true,
    config_key: Some("zellij"),
    config_parse: None,
    tools: &[],
    pieces: &[],
    section: "trabajo",
};

/// `/api/homelab/*` proxy (web Sistema / Servicios).
pub const SYSTEM: ModuleInfo = ModuleInfo {
    id: "system",
    title: "Sistema",
    requires: &[],
    agent_facing: false,
    server: true,
    config_key: None,
    config_parse: None,
    tools: &[],
    pieces: &[],
    section: "sistema",
};

/// Every module, in registration / render order.
pub const CATALOG: &[&ModuleInfo] = &[
    &WORK, &OPENCODE, &CODEX, &ISLAND, &PIZARRA, &ZELLIJ, &SYSTEM,
];

pub fn get(id: &str) -> Option<&'static ModuleInfo> {
    CATALOG.iter().copied().find(|m| m.id == id)
}

/// A context piece by id, with the module that owns it.
pub fn piece(id: &str) -> Option<(&'static ModuleInfo, &'static PieceInfo)> {
    CATALOG
        .iter()
        .copied()
        .find_map(|m| m.pieces.iter().find(|p| p.id == id).map(|p| (m, p)))
}

/// Catalog entry as JSON (`/api/modules`, `contracts/catalog.json` read by the plugin tests).
pub fn to_json(m: &ModuleInfo) -> serde_json::Value {
    serde_json::json!({
        "id": m.id,
        "title": m.title,
        "section": m.section,
        "requires": m.requires,
        "agent_facing": m.agent_facing,
        "server": m.server,
        "tools": m.tools,
        "pieces": m.pieces.iter().map(|p| serde_json::json!({
            "id": p.id,
            "default_mode": p.default_mode.as_str(),
            "source": p.source.as_str(),
            "file": match p.source { PieceSource::StateFile(f) => Some(f), _ => None },
            "budget": p.budget,
            "max_age_s": p.max_age_s,
        })).collect::<Vec<_>>(),
    })
}

/// Whether the module has what it needs in `cfg` (web visibility, `/api/modules`).
/// Plugin-only and config-less modules are always configured.
pub fn configured(id: &str, cfg: &crate::config::Config) -> bool {
    match id {
        "work" => !cfg.projects.is_empty(),
        "opencode" => cfg.opencode.server.is_some() || cfg.opencode.wsl.is_some(),
        "codex" => cfg.codex.is_some(),
        "pizarra" => cfg.pizarra.is_some(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn catalog_is_consistent() {
        let mut ids = BTreeSet::new();
        let mut tools = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for m in CATALOG {
            assert!(ids.insert(m.id), "duplicate module {}", m.id);
            assert!(
                ["trabajo", "personal", "sistema"].contains(&m.section),
                "{}",
                m.id
            );
            for r in m.requires {
                assert!(
                    get(r).is_some_and(|d| d.agent_facing),
                    "{} requires {r}",
                    m.id
                );
            }
            if !m.agent_facing {
                assert!(m.tools.is_empty() && m.pieces.is_empty(), "{}", m.id);
            }
            if let Some(k) = m.config_key {
                assert!(keys.insert(k), "section [{k}] claimed twice");
            }
            for t in m.tools {
                assert!(tools.insert(*t), "tool {t} in two modules");
            }
            for p in m.pieces {
                assert!(p.id.starts_with(&format!("{}.", m.id)), "{}", p.id);
                assert!(p.budget > 0, "{}", p.id);
                if p.max_age_s.is_some() {
                    assert_eq!(p.source, PieceSource::Inline, "{}", p.id);
                }
            }
        }
        assert_eq!(get("opencode").unwrap().requires, &["work"]);
        assert!(get("nope").is_none());
    }

    /// plugin.yaml `provides_tools` must stay the union of every module's tools.
    #[test]
    fn plugin_manifest_lists_the_catalog_tools() {
        let yaml = include_str!("../../../hermes-plugin/hub-work/plugin.yaml");
        let manifest: BTreeSet<&str> = yaml
            .lines()
            .skip_while(|l| *l != "provides_tools:")
            .skip(1)
            .take_while(|l| l.starts_with("  - "))
            .map(|l| l.trim_start_matches("  - ").trim())
            .collect();
        let catalog: BTreeSet<&str> = CATALOG
            .iter()
            .flat_map(|m| m.tools.iter().copied())
            .collect();
        assert_eq!(manifest.len(), 34);
        assert_eq!(manifest, catalog);
    }

    /// `contracts/catalog.json` = the catalog the plugin tests compare their modules with
    /// (tools, pieces, budgets, requires). Regenerate with `HUB_WORK_SNAPSHOT_UPDATE=1`.
    #[test]
    fn catalog_contract_is_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/catalog.json");
        let v = serde_json::Value::Array(CATALOG.iter().map(|m| to_json(m)).collect());
        let text = serde_json::to_string_pretty(&v).unwrap() + "\n";
        if std::env::var("HUB_WORK_SNAPSHOT_UPDATE").as_deref() == Ok("1") {
            std::fs::write(path, &text).unwrap();
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }
}
