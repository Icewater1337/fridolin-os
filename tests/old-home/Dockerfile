# A computer as fridolin knows it, for tests/move.py: Linux with a Docker of its own, in
# which fridolin's core runs as anywhere else, and fridolin's node beside it. All of it
# is in this one container. It never sees the Docker of the computer it runs on.
FROM docker:29-dind
RUN apk add --no-cache tailscale jq bash curl git python3 iptables && touch /old-home
COPY start.sh core.sh /
ENTRYPOINT ["/bin/bash", "/start.sh"]
