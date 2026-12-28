# The ordinary Linux programs around Claude Code, as a file tree for our kernel.
# Docker is only the unpacking tool on the build machine. Nothing of it, and no
# Linux kernel, ends up in the system.
FROM node:26-bookworm-slim
ARG CLAUDE_VERSION=2.1.351
ARG TARGETARCH
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends \
      git python3 ripgrep procps busybox-static ca-certificates less strace >/dev/null \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/* /usr/share/doc /usr/share/man /usr/share/locale
RUN set -e; case "$TARGETARCH" in amd64) a=x64;; arm64) a=arm64;; esac; \
    mkdir /tmp/c && cd /tmp/c \
 && npm pack --silent @anthropic-ai/claude-code-linux-$a@$CLAUDE_VERSION \
 && tar xzf *.tgz && install -m755 package/claude /usr/local/bin/claude \
 && cd / && rm -rf /tmp/c /root/.npm
# One real MCP server, for the recording and the interactive check.
RUN npm install -g --silent @modelcontextprotocol/server-filesystem && rm -rf /root/.npm
# Python's own tests know Linux's behaviour in detail: a check for our kernel.
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends libpython3.11-testsuite netbase >/dev/null \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/*
