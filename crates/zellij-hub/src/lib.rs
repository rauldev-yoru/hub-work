//! Pure state machine of the `zellij-hub` plugin (no Zellij calls here, so
//! it is unit-tested on the host). `main.rs` feeds it events and performs the
//! returned [`Action`]s.
//!
//! - Only the instance living in the focused tab ("leader") polls:
//!   one plugin pane per tab must not mean N pollers.
//! - Poll every [`POLL_SECS`]; failures back off exponentially up to
//!   [`MAX_BACKOFF_SECS`] and the bar quietly says "hub offline".
//! - Zellij is READ-ONLY toward the hub's active worktree: switching tabs
//!   never changes it (only the hub web/API, `hw use` or the agent do).
//! - Hub → Zellij: an *edge* in the hub's active worktree jumps to its tab
//!   (if one is open). A new leader's first poll is only a baseline.
use serde::Deserialize;

pub const POLL_SECS: f64 = 5.0;

/// Bar text when the layout gives the plugin no `hub_url` (there is no
/// built-in host: the hub's layouts always pass it).
pub const NO_HUB_URL: &str =
    "hub: falta hub_url en la config del plugin (regenera el layout con el hub)";

/// `hub_url` from the plugin configuration (trimmed, no trailing slash);
/// `None` when missing or blank.
pub fn hub_url_from(cfg: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let u = cfg.get("hub_url")?.trim().trim_end_matches('/');
    (!u.is_empty()).then(|| u.to_string())
}
pub const MAX_BACKOFF_SECS: f64 = 60.0;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct TabMap {
    pub tab: String,
    pub project: String,
    pub worktree_id: i64,
    pub side: String,
    pub branch: Option<String>,
    pub validation: Option<String>,
}

/// `GET /api/zellij/status`
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Status {
    /// hub's active project
    #[serde(default)]
    pub project: Option<String>,
    pub active: Option<i64>,
    pub heavy_running: usize,
    pub max_heavy_jobs: usize,
    pub tabs: Vec<TabMap>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    FetchStatus,
    GoToTab(String),
}

#[derive(Debug, Default)]
pub struct Core {
    pub now: f64,
    pub status: Option<Status>,
    pub failures: u32,
    /// position of the tab this instance lives in
    pub my_tab: Option<usize>,
    /// name of the focused tab
    pub focused: Option<String>,
    focused_pos: Option<usize>,
    next_poll_at: f64,
    poll_in_flight: bool,
    /// hub active seen on the previous poll (None = no baseline yet)
    baseline: Option<Option<i64>>,
}

impl Core {
    pub fn is_leader(&self) -> bool {
        self.my_tab.is_some() && self.my_tab == self.focused_pos
    }

    pub fn offline(&self) -> bool {
        self.failures > 0
    }

    pub fn backoff(&self) -> f64 {
        if self.failures == 0 {
            POLL_SECS
        } else {
            (POLL_SECS * 2f64.powi(self.failures.min(8) as i32)).min(MAX_BACKOFF_SECS)
        }
    }

    fn tab_for(&self, name: &str) -> Option<&TabMap> {
        self.status.as_ref()?.tabs.iter().find(|t| t.tab == name)
    }

    /// Worktree shown in the bar: the focused tab's, else the hub's active one.
    pub fn shown(&self) -> Option<&TabMap> {
        let st = self.status.as_ref()?;
        self.focused
            .as_deref()
            .and_then(|f| self.tab_for(f))
            .or_else(|| st.tabs.iter().find(|t| Some(t.worktree_id) == st.active))
    }

    fn set_leader(&mut self, was: bool) {
        if self.is_leader() && !was {
            self.baseline = None;
            self.next_poll_at = self.now;
        }
    }

    /// The plugin learned which tab it lives in (PaneUpdate).
    pub fn on_my_tab(&mut self, pos: Option<usize>) {
        let was = self.is_leader();
        self.my_tab = pos;
        self.set_leader(was);
    }

    /// TabUpdate: (position, name, active) of every tab.
    pub fn on_tabs(&mut self, tabs: &[(usize, String, bool)]) {
        let was = self.is_leader();
        let f = tabs.iter().find(|t| t.2);
        self.focused_pos = f.map(|t| t.0);
        self.focused = f.map(|t| t.1.clone());
        self.set_leader(was);
    }

    /// Focused tab position queried on every tick (hidden instances get no
    /// TabUpdate, so this is how a former leader learns it lost focus).
    pub fn on_focused_pos(&mut self, pos: usize) {
        if self.focused_pos != Some(pos) {
            let was = self.is_leader();
            self.focused_pos = Some(pos);
            self.set_leader(was);
        }
    }

    /// Timer tick (`now` = seconds since load).
    pub fn on_tick(&mut self, now: f64) -> Vec<Action> {
        self.now = now;
        let mut out = vec![];
        if !self.is_leader() {
            return out;
        }
        if now >= self.next_poll_at && !self.poll_in_flight {
            self.poll_in_flight = true;
            out.push(Action::FetchStatus);
        }
        out
    }

    /// Result of `GET status` (None = network error / non-2xx / bad JSON).
    pub fn on_status(&mut self, st: Option<Status>) -> Vec<Action> {
        self.poll_in_flight = false;
        let mut out = vec![];
        match st {
            None => {
                self.failures = self.failures.saturating_add(1);
                self.next_poll_at = self.now + self.backoff();
                return out;
            }
            Some(st) => {
                self.failures = 0;
                self.next_poll_at = self.now + POLL_SECS;
                let active = st.active;
                let changed = matches!(self.baseline, Some(prev) if prev != active);
                self.status = Some(st);
                self.baseline = Some(active);
                if changed && self.is_leader() {
                    if let Some(t) = self
                        .status
                        .as_ref()
                        .and_then(|s| s.tabs.iter().find(|t| Some(t.worktree_id) == active))
                    {
                        if self.focused.as_deref() != Some(t.tab.as_str()) {
                            out.push(Action::GoToTab(t.tab.clone()));
                            self.focused = Some(t.tab.clone());
                        }
                    }
                }
            }
        }
        out
    }
}

/// Direct Alt shortcuts of the `hwz` config, shown on the right of the bar
/// (long form when it fits, else short).
pub const HINTS: &str =
    "Alt+t tab · Alt+1..9 ir · Alt+w cerrar · Alt+n panel · Alt+flechas foco · Alt+p hub";
pub const HINTS_SHORT: &str = "Alt: t tab · 1-9 · w cerrar · n panel · ←→ foco · p hub";

/// One status line (ANSI colors), clipped to `cols` characters: hub state on
/// the left, shortcut hints on the right (dropped first when space runs out).
pub fn render_line(c: &Core, cols: usize) -> String {
    const DIM: &str = "\u{1b}[2m";
    const RST: &str = "\u{1b}[0m";
    let (left, used) = render_state(c, cols);
    let free = cols.saturating_sub(used);
    let hint = [HINTS, HINTS_SHORT]
        .into_iter()
        .find(|h| h.chars().count() + 3 <= free);
    match hint {
        Some(h) => format!("{left}{DIM} │ {h}{RST}"),
        None => left,
    }
}

fn render_state(c: &Core, cols: usize) -> (String, usize) {
    const DIM: &str = "\u{1b}[2m";
    const RST: &str = "\u{1b}[0m";
    let Some(st) = c.status.as_ref() else {
        let msg = clip(if c.offline() { "hub offline" } else { "hub…" }, cols);
        return (format!("{DIM}{msg}{RST}"), msg.chars().count());
    };
    if c.offline() {
        let msg = clip("hub offline", cols);
        return (format!("{DIM}{msg}{RST}"), msg.chars().count());
    }
    let mut parts: Vec<(String, &str)> = vec![];
    match c.shown() {
        Some(t) => {
            parts.push((t.project.clone(), "\u{1b}[35m"));
            let mark = if Some(t.worktree_id) == st.active {
                "● "
            } else {
                "○ "
            };
            let branch = t
                .branch
                .clone()
                .unwrap_or_else(|| format!("#{}", t.worktree_id));
            parts.push((format!("{mark}{branch}"), "\u{1b}[1;35m"));
            parts.push((t.side.clone(), "\u{1b}[36m"));
            parts.push((
                format!("heavy {}/{}", st.heavy_running, st.max_heavy_jobs),
                if st.heavy_running >= st.max_heavy_jobs {
                    "\u{1b}[33m"
                } else {
                    ""
                },
            ));
            let (v, col) = match t.validation.as_deref() {
                Some("ok") => ("✓ ok", "\u{1b}[32m"),
                Some("fail") => ("✗ fail", "\u{1b}[31m"),
                Some("running") => ("… running", "\u{1b}[33m"),
                Some("queued") => ("… queued", "\u{1b}[33m"),
                Some(other) => (other, DIM),
                None => ("sin validar", DIM),
            };
            parts.push((v.to_string(), col));
        }
        None => {
            if let Some(p) = &st.project {
                parts.push((p.clone(), "\u{1b}[35m"));
            }
            parts.push(("terminal · Alt+p abre un worktree".into(), DIM));
            parts.push((
                format!("heavy {}/{}", st.heavy_running, st.max_heavy_jobs),
                "",
            ));
        }
    }
    let mut used = 0;
    let mut out = String::new();
    for (i, (txt, col)) in parts.iter().enumerate() {
        let sep = if i == 0 { "" } else { " · " };
        let piece = format!("{sep}{txt}");
        let n = piece.chars().count();
        if used + n > cols {
            let c = clip(&piece, cols - used);
            used += c.chars().count();
            out.push_str(&c);
            break;
        }
        used += n;
        out.push_str(&format!("{col}{piece}{RST}"));
    }
    (out, used)
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(active: Option<i64>) -> Status {
        Status {
            project: Some("p".into()),
            active,
            heavy_running: 1,
            max_heavy_jobs: 2,
            tabs: vec![
                TabMap {
                    tab: "a".into(),
                    project: "p".into(),
                    worktree_id: 1,
                    side: "server".into(),
                    branch: Some("a".into()),
                    validation: Some("ok".into()),
                },
                TabMap {
                    tab: "b".into(),
                    project: "p".into(),
                    worktree_id: 2,
                    side: "wsl".into(),
                    branch: Some("b".into()),
                    validation: None,
                },
            ],
        }
    }

    fn tabs(focus: usize) -> Vec<(usize, String, bool)> {
        ["a", "b", "scratch"]
            .iter()
            .enumerate()
            .map(|(i, n)| (i, n.to_string(), i == focus))
            .collect()
    }

    /// leader instance in tab 0, baseline active=1
    fn leader() -> Core {
        let mut c = Core::default();
        c.on_my_tab(Some(0));
        c.on_tabs(&tabs(0));
        assert_eq!(c.on_tick(0.0), vec![Action::FetchStatus]);
        assert!(c.on_status(Some(st(Some(1)))).is_empty());
        c
    }

    #[test]
    fn hub_url_comes_only_from_the_plugin_config() {
        use std::collections::BTreeMap;
        let cfg = |v: Option<&str>| -> BTreeMap<String, String> {
            v.map(|v| [("hub_url".to_string(), v.to_string())].into())
                .unwrap_or_default()
        };
        assert_eq!(
            hub_url_from(&cfg(Some(" https://h.example:8796/ "))).as_deref(),
            Some("https://h.example:8796")
        );
        assert_eq!(hub_url_from(&cfg(Some("  "))), None);
        assert_eq!(hub_url_from(&cfg(None)), None);
    }

    #[test]
    fn only_the_focused_tab_instance_polls() {
        let mut c = Core::default();
        c.on_my_tab(Some(1));
        c.on_tabs(&tabs(0));
        assert!(c.on_tick(0.0).is_empty());
        assert!(c.on_tick(100.0).is_empty());
        c.on_tabs(&tabs(1));
        assert_eq!(c.on_tick(101.0), vec![Action::FetchStatus]);
        // no second fetch while one is in flight
        assert!(c.on_tick(200.0).is_empty());
    }

    #[test]
    fn former_leader_stops_when_focus_moves_without_tabupdate() {
        let mut c = leader();
        c.on_focused_pos(1);
        assert!(!c.is_leader());
        assert!(c.on_tick(100.0).is_empty());
        c.on_focused_pos(0);
        assert_eq!(c.on_tick(101.0), vec![Action::FetchStatus]);
    }

    #[test]
    fn stale_status_of_new_leader_never_posts() {
        // instance in tab 0 holds an old status saying active=2; hub really
        // has 1 already -> its first fresh poll is only a baseline (no jump)
        let mut c = Core {
            status: Some(st(Some(2))),
            ..Default::default()
        };
        c.on_my_tab(Some(0));
        c.on_tabs(&tabs(0));
        assert_eq!(c.on_tick(0.0), vec![Action::FetchStatus]);
        assert!(c.on_tick(5.0).is_empty(), "no post from stale status");
        assert!(c.on_status(Some(st(Some(1)))).is_empty());
        assert!(c.on_tick(9.0).is_empty());
    }

    #[test]
    fn backoff_doubles_to_60_and_resets() {
        let mut c = leader();
        let mut delays = vec![];
        let mut t = 5.0;
        for _ in 0..6 {
            assert_eq!(c.on_tick(t), vec![Action::FetchStatus]);
            c.on_status(None);
            let d = c.backoff();
            delays.push(d);
            assert!(c.on_tick(t + d - 0.5).is_empty(), "polled before backoff");
            t += d;
        }
        assert_eq!(delays, vec![10.0, 20.0, 40.0, 60.0, 60.0, 60.0]);
        assert!(render_line(&c, 80).contains("hub offline"));
        assert_eq!(c.on_tick(t), vec![Action::FetchStatus]);
        c.on_status(Some(st(Some(1))));
        assert_eq!(c.backoff(), POLL_SECS);
        assert!(!render_line(&c, 80).contains("offline"));
    }

    /// Zellij is read-only toward the hub: focusing a worktree tab that is
    /// not the hub's active one never emits anything but polls.
    #[test]
    fn switching_tab_never_changes_hub_active() {
        let mut d = Core::default();
        d.on_my_tab(Some(1));
        d.on_tabs(&tabs(1));
        let mut all = d.on_tick(0.0);
        all.extend(d.on_status(Some(st(Some(1)))));
        for t in 1..30 {
            let a = d.on_tick(t as f64);
            if a.contains(&Action::FetchStatus) {
                all.extend(a);
                all.extend(d.on_status(Some(st(Some(1)))));
            }
        }
        assert!(
            all.iter().all(|a| *a == Action::FetchStatus),
            "only polls: {all:?}"
        );
        // bar: focused tab b shown as not-active (○)
        assert!(render_line(&d, 200).contains("○ b"));
    }

    #[test]
    fn unmapped_tab_never_posts() {
        let mut c = Core::default();
        c.on_my_tab(Some(2));
        c.on_tabs(&tabs(2));
        c.on_tick(0.0);
        c.on_status(Some(st(Some(1))));
        assert!(c.on_tick(2.0).is_empty());
        assert!(render_line(&c, 80).contains("a"), "shows hub active");
    }

    #[test]
    fn hub_change_jumps_to_tab_without_posting_back() {
        let mut c = leader();
        assert_eq!(c.on_tick(5.0), vec![Action::FetchStatus]);
        assert_eq!(
            c.on_status(Some(st(Some(2)))),
            vec![Action::GoToTab("b".into())]
        );
        // Zellij focuses tab b: this instance (tab 0) stops leading, and the
        // tab-1 instance only polls
        c.on_tabs(&tabs(1));
        assert!(c.on_tick(6.0).is_empty());
        let mut d = Core::default();
        d.on_my_tab(Some(1));
        d.status = Some(st(Some(2)));
        d.on_tabs(&tabs(1));
        assert_eq!(d.on_tick(6.0), vec![Action::FetchStatus]);
        assert!(d.on_status(Some(st(Some(2)))).is_empty());
        assert!(d.on_tick(10.0).is_empty());
    }

    #[test]
    fn first_poll_of_new_leader_is_baseline_only() {
        let mut c = Core::default();
        c.on_my_tab(Some(2));
        c.on_tabs(&tabs(2));
        c.on_tick(0.0);
        assert!(c.on_status(Some(st(Some(2)))).is_empty());
    }

    #[test]
    fn render_shows_branch_side_heavy_validation() {
        let c = leader();
        let l = render_line(&c, 200);
        for s in ["p", "● a", "server", "heavy 1/2", "✓ ok", "Alt+p hub"] {
            assert!(l.contains(s), "{l}");
        }
        let short = render_line(&c, 10);
        assert!(short.chars().filter(|c| !c.is_control()).count() <= 30);
        assert!(!short.contains("Alt"), "hints dropped when tight");
        let mid = render_line(&c, 100);
        assert!(
            mid.contains("Alt: t tab"),
            "short hints at mid width: {mid}"
        );
    }

    #[test]
    fn plain_tab_without_worktrees_shows_project_and_hint() {
        let mut c = Core::default();
        c.on_my_tab(Some(0));
        c.on_tabs(&[(0, "terminal".into(), true)]);
        c.on_tick(0.0);
        let mut s = st(None);
        s.tabs.clear();
        assert!(c.on_status(Some(s)).is_empty());
        assert!(c.on_tick(3.0).is_empty(), "plain tab: nothing but polls");
        let l = render_line(&c, 200);
        assert!(
            l.contains("p") && l.contains("Alt+p abre un worktree") && l.contains("Alt+t tab"),
            "{l}"
        );
    }
}
