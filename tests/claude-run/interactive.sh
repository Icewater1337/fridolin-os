#!/bin/bash
# An interactive session of Claude Code in a terminal, driven by a script.
HOME_DIR=/tmp/hi
. "$(dirname "$0")/env.sh"
python3 "$here/interactive.py" "$@"
