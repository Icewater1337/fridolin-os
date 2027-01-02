# The ordinary Linux programs around Claude Code, as a file tree for our kernel.
# Docker is only the unpacking tool on the build machine. Nothing of it, and no
# Linux kernel, ends up in the system.
FROM node:26-bookworm-slim AS programs
ARG CLAUDE_VERSION=2.1.351
ARG TARGETARCH
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends \
      git curl jq make unzip python3 ripgrep procps busybox-static ca-certificates less strace >/dev/null \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/* /usr/share/doc /usr/share/man /usr/share/locale
RUN set -e; case "$TARGETARCH" in amd64) a=x64;; arm64) a=arm64;; esac; \
    mkdir /tmp/c && cd /tmp/c \
 && npm pack --silent @anthropic-ai/claude-code-linux-$a@$CLAUDE_VERSION \
 && tar xzf *.tgz && install -m755 package/claude /usr/local/bin/claude \
 && cd / && rm -rf /tmp/c /root/.npm
# GitHub's program, newer than Debian's: it also tells who built an image (fridolin-update).
# Version and checksums are those of fridolin's own image.
ARG GH=2.108.0
RUN set -eu; cd /tmp; case "$TARGETARCH" in \
      amd64) s=09e70fd99387e52be0194131aafbac111d3404970ccc0a936f77654bba5f691e ;; \
      arm64) s=46bb1b078dc84ce817b6a14dc1eeb3e1d7c7e6c16f61a84b73ed8a2f4466df02 ;; \
    esac; \
    curl -fsSL --retry 5 --retry-all-errors -o gh.tgz https://github.com/cli/cli/releases/download/v$GH/gh_${GH}_linux_$TARGETARCH.tar.gz; \
    echo "$s  gh.tgz" | sha256sum -c - >/dev/null; \
    tar xzf gh.tgz --strip-components=2 gh_${GH}_linux_$TARGETARCH/bin/gh; install -m755 gh /usr/local/bin/gh; rm -rf /tmp/*
# The user in a bucket.
RUN groupmod -n agent node && usermod -l agent -d /home/agent -c agent node && rm -rf /home/node && install -d -o agent -g agent /home/agent
# Whoever is in this group may use containers.
RUN groupadd --gid 10004 containers && useradd --uid 10004 --gid 10004 --home-dir /data/containers --shell /usr/sbin/nologin containers
# fridolin, and who fetches new versions of it.
RUN groupadd --gid 10001 fridolin && useradd --uid 10001 --gid 10001 --home-dir /data/fridolin/home --shell /bin/bash fridolin
RUN groupadd --gid 10005 packages && useradd --uid 10005 --gid 10005 --home-dir /data/packages --shell /usr/sbin/nologin packages

# ---- the system: what fridolin runs besides, and its user ----
FROM programs AS system
ARG TARGETARCH
ARG RESTIC=0.20.0 RCLONE=1.76.1 LITESTREAM=0.5.21
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends tzdata ffmpeg openssh-client curl jq sqlite3 age bzip2 unzip nano >/dev/null \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/* /usr/share/doc /usr/share/man /usr/share/locale
# The versions and checksums are those of fridolin's own image.
RUN set -eu; cd /tmp; get() { curl -fsSL --retry 5 --retry-all-errors -o "$1" "$2"; echo "$3  $1" | sha256sum -c - >/dev/null; }; \
    case "$TARGETARCH" in \
      amd64) r=0ccd9fa7885074a24603b051e01bf9bd8b5e45d6a1791e9d9887e9e9372107f7; c=76e009a1d5d9325eeec3f9e0f6140c48f7b06a8cc66cec4d8ce8f1024ffa6c31; la=x86_64; l=c6bf22d41d4d33a1b7bdcab72babba74f412d20b3404ac4079dd32902c914cb6 ;; \
      arm64) r=1188daded239bccb5952a01d2ad33e77a0d3dc34f9d9fc1e7fdda618d44938ef; c=3eef4b7ed3f71f9d8c37ab63939caafb35f61441819bb91c53b4ce5c1181c698; la=arm64; l=9633042e7586712b44412c8e4326175cb27ffd23f44696a2cea82100685be066 ;; \
    esac; \
    get restic.bz2 https://github.com/restic/restic/releases/download/v$RESTIC/restic_${RESTIC}_linux_$TARGETARCH.bz2 $r; \
    get rclone.zip https://github.com/rclone/rclone/releases/download/v$RCLONE/rclone-v$RCLONE-linux-$TARGETARCH.zip $c; \
    get litestream.tgz https://github.com/benbjohnson/litestream/releases/download/v$LITESTREAM/litestream-$LITESTREAM-linux-$la.tar.gz $l; \
    bunzip2 restic.bz2; unzip -q rclone.zip; tar xzf litestream.tgz litestream; \
    install -m755 restic rclone-*/rclone litestream /usr/local/bin/; rm -rf /tmp/*
RUN git config --system --add safe.directory '*'
RUN groupadd --gid 10002 fride && useradd --uid 10002 --gid 10002 --home-dir /data/fride/home --shell /bin/bash fride

RUN groupadd --gid 10003 pc && useradd --uid 10003 --gid 10003 --home-dir /data/pc --shell /usr/sbin/nologin pc

# ---- the firmware that PCs in machines of ours start with (docs/WINDOWS.md) ----
FROM debian:trixie-slim AS unpacked
RUN apt-get update -qq && cd /tmp && apt-get download -qq ovmf && dpkg -x ovmf_*.deb /ovmf && mkdir /out \
 && cp /ovmf/usr/share/OVMF/OVMF_CODE_4M.fd /out/pc-firmware && cp /ovmf/usr/share/OVMF/OVMF_VARS_4M.fd /out/pc-settings \
 && cp /ovmf/usr/share/doc/ovmf/copyright /out/pc-firmware.copyright
FROM scratch AS firmware
COPY --from=unpacked /out/ /

# ---- the checks: a real MCP server and Python's tests ----
FROM programs AS tests
# One real MCP server, for the recording and the interactive check.
RUN npm install -g --silent @modelcontextprotocol/server-filesystem && rm -rf /root/.npm
# Python's own tests know Linux's behaviour in detail: a check for our kernel.
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends libpython3.11-testsuite netbase >/dev/null \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/*
