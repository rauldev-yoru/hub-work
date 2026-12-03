#!/usr/bin/env bash
# Headless e2e of the hwz Zellij UX (run in WSL). Isolated XDG dirs, mock hub on 127.0.0.1:18795.
# Usage (from the server): curl -s localhost:8795/api/projects/yape/worktrees/19/layout?viewer=wsl > wt19.kdl;
#   scp zellij/e2e/{e2e-wsl.sh,mock_hub.py} wt19.kdl wsl-pc:.cache/hwz-e2e/ && ssh wsl-pc bash .cache/hwz-e2e/e2e-wsl.sh
set -u
T=$HOME/.cache/hwz-e2e; P=18795; M=http://127.0.0.1:$P
export XDG_CONFIG_HOME=$T/cfg XDG_CACHE_HOME=$T/cache HUB_WORK_URL=$M
Z() { zellij -s hwze action "$@"; }
tabs() { Z query-tab-names | paste -sd'|' -; }
step() { echo "== $*"; }
mkdir -p $T/cfg/zellij/layouts $T/cache/zellij; : > $T/posts.log
cp ~/.config/zellij/config.kdl $T/cfg/zellij/
sed "s#https://homelab.tail108b7d.ts.net:8796#$M#" ~/.config/zellij/layouts/hub.kdl > $T/cfg/zellij/layouts/hub.kdl
sed "s#https://homelab.tail108b7d.ts.net:8796#$M#" $T/wt19.kdl > $T/wt19-mock.kdl
cp ~/.cache/zellij/permissions.kdl $T/cache/zellij/
python3 $T/mock_hub.py $P $T/posts.log $T/wt19-mock.kdl & MOCK=$!
trap 'zellij kill-session hwze >/dev/null 2>&1; tmux kill-session -t hwze 2>/dev/null; kill $MOCK 2>/dev/null' EXIT
sleep 0.5
tmux new-session -d -s hwze -x 200 -y 45 "env XDG_CONFIG_HOME=$XDG_CONFIG_HOME XDG_CACHE_HOME=$XDG_CACHE_HOME HUB_WORK_URL=$M bash -c 'cd ~ && zellij attach -c hwze options --default-layout $T/cfg/zellij/layouts/hub.kdl'"
sleep 5
step "1 base session (plain): tabs=$(tabs)"
tmux capture-pane -p -t hwze | tail -1 | sed 's/\x1b\[[0-9;]*m//g'
step "2 Alt+t new plain tab"; tmux send-keys -t hwze M-t; sleep 2; echo "tabs=$(tabs)"
tmux capture-pane -p -t hwze | tail -1
step "3 Alt+1 back to tab 1"; tmux send-keys -t hwze M-1; sleep 2; tmux capture-pane -p -t hwze | head -1
step "4 Alt+p picker"; tmux send-keys -t hwze M-p; sleep 3; tmux capture-pane -p -t hwze | grep -E "worktree>|rh/fix|feat/x|Enter" | head -6
tmux send-keys -t hwze "sales"; sleep 1; tmux send-keys -t hwze Enter; sleep 6
echo "tabs=$(tabs)"
step "5 sync: posts after focusing the worktree tab"; sleep 4; cat $T/posts.log
step "6 Alt+p again on the same worktree focuses, no duplicate"; tmux send-keys -t hwze M-1; sleep 2; tmux send-keys -t hwze M-p; sleep 3; tmux send-keys -t hwze "sales"; sleep 1; tmux send-keys -t hwze Enter; sleep 3; echo "tabs=$(tabs)"
step "7 plain tabs never POST"; n=$(wc -l < $T/posts.log); tmux send-keys -t hwze M-2; sleep 4; tmux send-keys -t hwze M-1; sleep 4; echo "posts before=$n after=$(wc -l < $T/posts.log)"
step "8 Alt+w + n keeps the tab, Alt+w + s closes it"; tmux send-keys -t hwze M-2; sleep 1; tmux send-keys -t hwze M-w; sleep 2; tmux capture-pane -p -t hwze | grep -o "¿Cerrar[^]]*]" | head -1; tmux send-keys -t hwze n; sleep 2; echo "after n: $(tabs)"
tmux send-keys -t hwze M-w; sleep 2; tmux send-keys -t hwze s; sleep 2; echo "after s: $(tabs)"
step "9 final screen (tab bar + hub bar)"; tmux capture-pane -p -t hwze | sed -n '1p;$p'
