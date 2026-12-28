#!/bin/bash
# The scripted run with a real MCP server beside it.
. "$(dirname "$0")/env.sh"
cd /work || exit 1
echo '{"mcpServers":{"fs":{"command":"mcp-server-filesystem","args":["/work"]}}}' > "$HOME/mcp.json"
out=$(claude -p 'try the tools' --mcp-config "$HOME/mcp.json" --dangerously-skip-permissions --debug-file /tmp/debug </dev/null 2>&1)
[ "$out" = done ] || { echo "FAIL: $out"; exit 1; }
grep -iE 'mcp.*fs.*(connected|capabilities)' /tmp/debug | head -2 | grep . || { echo "FAIL: the MCP server did not connect"; exit 1; }
echo "MCP PASS"
