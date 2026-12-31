#!/usr/bin/env bash
# Headless e2e of the hwz Zellij UX (run in WSL). Isolated XDG dirs, mock hub on 127.0.0.1:18795.
# Usage (from the server): curl -s localhost:8795/api/projects/yape/worktrees/19/layout?viewer=wsl > wt19.kdl;
#   scp zellij/e2e/{e2e-wsl.sh,mock_hub.py} zellij/hwz wt19.kdl wsl-pc:.cache/hwz-e2e/ && ssh wsl-pc bash .cache/hwz-e2e/e2e-wsl.sh
set -u
FAIL=0
T=$HOME/.cache/hwz-e2e; P=18795; M=http://127.0.0.1:$P
export XDG_CONFIG_HOME=$T/cfg XDG_CACHE_HOME=$T/cache HUB_WORK_URL=$M
Z() { zellij -s hwze action "$@"; }
tabs() { Z query-tab-names | paste -sd'|' -; }
focused() { Z dump-layout | sed -n 's/^ *tab name="\([^"]*\)".*focus=true.*/\1/p' | head -1; }
step() { echo "== $*"; }
mkdir -p $T/cfg/zellij/layouts $T/cache/zellij; : > $T/posts.log
cp ~/.config/zellij/config.kdl $T/cfg/zellij/
# point every plugin `hub_url "<whatever the real layout has>"` at the mock hub
mock_url() { sed -E "s#^([[:space:]]*hub_url[[:space:]]+)\"[^\"]*\"#\\1\"$M\"#" "$1"; }
mock_url ~/.config/zellij/layouts/hub.kdl > $T/cfg/zellij/layouts/hub.kdl
mock_url $T/wt19.kdl > $T/wt19-mock.kdl
cp ~/.cache/zellij/permissions.kdl $T/cache/zellij/
python3 $T/mock_hub.py $P $T/posts.log $T/wt19-mock.kdl & MOCK=$!
trap 'zellij delete-session --force hwze >/dev/null 2>&1; tmux kill-session -t hwze 2>/dev/null; kill $MOCK 2>/dev/null' EXIT
zellij delete-session --force hwze >/dev/null 2>&1  # no resurrection of a previous run
sleep 0.5
tmux new-session -d -s hwze -x 200 -y 45 "env XDG_CONFIG_HOME=$XDG_CONFIG_HOME XDG_CACHE_HOME=$XDG_CACHE_HOME HUB_WORK_URL=$M bash -c 'cd ~ && zellij attach -c hwze options --default-layout $T/cfg/zellij/layouts/hub.kdl'"
sleep 5
step "1 base session (plain): tabs=$(tabs)"
tmux capture-pane -p -t hwze | tail -1 | sed 's/\x1b\[[0-9;]*m//g'
step "2 Alt+t new plain tab"; tmux send-keys -t hwze M-t; sleep 2; echo "tabs=$(tabs)"
tmux capture-pane -p -t hwze | tail -1
step "3 Alt+1 back to tab 1"; tmux send-keys -t hwze M-1; sleep 2; tmux capture-pane -p -t hwze | head -1
step "4 Alt+p picker"; tmux send-keys -t hwze M-p; sleep 3; tmux capture-pane -p -t hwze | grep -E "worktree>|rh/fix|feat/x|#4|Enter" | head -8
tmux capture-pane -p -t hwze | grep -q "externo" && echo "ASSERT OK: picker lists externo worktrees" || { echo "ASSERT FAIL: no externo row"; FAIL=1; }
tmux send-keys -t hwze "sales"; sleep 1; tmux send-keys -t hwze Enter; sleep 6
echo "tabs=$(tabs)"
step "5 read-only: Alt+p open + focusing the worktree tab never POSTs"; sleep 6; echo "posts=$(wc -l < $T/posts.log)"; cat $T/posts.log
step "6 Alt+p again on the same worktree focuses, no duplicate"; tmux send-keys -t hwze M-1; sleep 2; tmux send-keys -t hwze M-p; sleep 3; tmux send-keys -t hwze "sales"; sleep 1; tmux send-keys -t hwze Enter; sleep 3; echo "tabs=$(tabs)"
step "7 tab switches never POST"; tmux send-keys -t hwze M-2; sleep 4; tmux send-keys -t hwze M-1; sleep 4; tmux send-keys -t hwze M-3; sleep 4; echo "posts=$(wc -l < $T/posts.log)"
step "7b hub -> zellij: hub active changes to #19 while on tab 1 -> plugin focuses the worktree tab"
tmux send-keys -t hwze M-1; sleep 7; echo "focused before: $(focused)"; curl -s $M/__set_active/19 >/dev/null; sleep 8
F=$(focused); echo "focused after: $F"
if [ "$F" = "rh/fix/sales-module-code-replacement" ]; then echo "ASSERT OK: hub -> zellij focus"; else echo "ASSERT FAIL: focus stayed on '$F'"; FAIL=1; fi
echo "bar: $(tmux capture-pane -p -t hwze | tail -1 | sed 's/\x1b\[[0-9;]*m//g')"
P_ALL=$(wc -l < $T/posts.log)
if [ "$P_ALL" -eq 0 ]; then echo "ASSERT OK: zero POSTs (tab switches + Alt+p)"; else echo "ASSERT FAIL: $P_ALL POSTs"; cat $T/posts.log; FAIL=1; fi
step "8 Alt+w + n keeps the tab, Alt+w + s closes it"; tmux send-keys -t hwze M-2; sleep 1; tmux send-keys -t hwze M-w; sleep 2; tmux capture-pane -p -t hwze | grep -o "¿Cerrar[^]]*]" | head -1; tmux send-keys -t hwze n; sleep 2; echo "after n: $(tabs)"
tmux send-keys -t hwze M-w; sleep 2; tmux send-keys -t hwze s; sleep 2; echo "after s: $(tabs)"
step "9 final screen (tab bar + hub bar)"; tmux capture-pane -p -t hwze | sed -n '1p;$p'
step "10 hwz never resurrects: kill session (EXITED) -> hwz starts clean; live -> hwz attaches"
H="env XDG_CONFIG_HOME=$XDG_CONFIG_HOME XDG_CACHE_HOME=$XDG_CACHE_HOME HUB_WORK_URL=$M HWZ_SESSION=hwze HWZ_LAYOUT=$T/cfg/zellij/layouts/hub.kdl bash $T/hwz"
echo "before kill: $(tabs)"; zellij kill-session hwze; sleep 2; tmux kill-session -t hwze 2>/dev/null
echo "listed: $(zellij list-sessions -n | grep hwze)"
tmux new-session -d -s hwze -x 200 -y 45 "$H"; sleep 6
echo "after hwz: $(tabs)"; [ "$(tabs)" = "terminal" ] && echo "ASSERT OK: clean session" || { echo "ASSERT FAIL: resurrected"; FAIL=1; }
tmux send-keys -t hwze M-t; sleep 2; tmux new-session -d -s hwze2 -x 200 -y 45 "$H"; sleep 4
echo "second hwz (live): $(tabs) clients=$(Z list-clients 2>/dev/null | tail -n +2 | wc -l)"; [ "$(tabs)" = "terminal|Tab #2" ] && echo "ASSERT OK: live session attached, not replaced" || { echo "ASSERT FAIL"; FAIL=1; }
tmux kill-session -t hwze2 2>/dev/null
exit $FAIL
