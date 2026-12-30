#!/bin/bash
# git with many files, worktrees, clones over a pipe and over HTTP, and gc.
set -eu; export HOME=$(mktemp -d); cd "$HOME"
git config --global user.name t; git config --global user.email t@example.com; git config --global init.defaultBranch main; git config --global protocol.file.allow always
git init -q one; cd one; for i in $(seq 300); do echo "file $i $RANDOM" > "f$i"; done; git add .; git commit -qm first
for i in $(seq 15); do echo "$i" >> f1; git commit -qam "change $i"; done
git worktree add -q ../tree -b side; echo side >> ../tree/f2; git -C ../tree commit -qam side; git merge -q side -m merge
git clone -q "file://$HOME/one" ../two; git clone -q --bare . ../bare.git; git -C ../two push -q ../bare.git HEAD:pushed; git gc -q; git fsck --strict
git -C ../bare.git update-server-info; cd ..; python3 -m http.server -d "$HOME" 8088 >/dev/null 2>&1 & web=$!; for i in $(seq 100); do (exec 3<>/dev/tcp/127.0.0.1/8088) 2>/dev/null && break; sleep 0.2; done; git clone -q http://127.0.0.1:8088/bare.git three; kill $web
[ "$(git -C three rev-parse HEAD)" = "$(git -C one rev-parse HEAD)" ]; [ "$(git -C three rev-list --count HEAD)" = 17 ] || git -C three rev-list --count HEAD
git -C two status --porcelain | wc -l | grep -qx 0; echo "GIT PASS"
