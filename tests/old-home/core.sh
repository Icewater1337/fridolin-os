#!/bin/bash
# fridolin's core, as "fridolin core start" makes it: a container of fridolin's image, its
# data in a volume. Only the program is this test's, the chat is the one without
# WhatsApp, and the AI the fake one. usage: core.sh IMAGE RUN, with /fridolin in place.
set -e
[ -e /old-home ] || { echo "not on a real computer"; exit 1; }
version=$(/fridolin version); d=$HOME/.config/fridolin; mkdir -p "$d" /image; cp /fridolin /image/fridolin
docker image inspect "$1" >/dev/null 2>&1 || docker pull -q "$1"
printf 'FROM %s\nCOPY fridolin /opt/fridolin/fridolin\n' "$1" | docker build -q -t "fridolin-core:$version" -f - /image >/dev/null
{
	printf 'services:\n  core:\n    command: ["run", "--container", "--no-whatsapp"]\n    extra_hosts:\n'
	for h in $NOBODY; do echo "      - \"$h:127.0.0.1\""; done
	echo "    environment:"
	for s in $SETTINGS; do echo "      - \"$s\""; done
	printf '    ports:\n      - "8766:8765"\n' # for the test, which looks in from outside
	printf 'volumes:\n  fridolin-data:\n    name: ${FRIDOLIN_VOLUME:-data-%s}\n  fridolin-home:\n    name: home-%s\n' "$2" "$2"
} >"$d/compose.host.yaml"
# A secret that has to come along. It opens nothing: the fake AI takes anything.
/fridolin core secrets list | grep -q 'missing.*CLAUDE_CODE_OAUTH_TOKEN' && echo "not-a-real-token-$2" | /fridolin core secrets set claude.oauth.token
/fridolin core start
until curl -fs -o /dev/null http://127.0.0.1:8765/health; do sleep .2; done
docker exec fridolin-core cat /data/config.json | jq '.nodes.enabled = true | .allowed_numbers = ["15550100001@s.whatsapp.net"] | .debounce.quiet_ms = 0 | .policy.max_runs_per_hour = 9999
	| .core.tailnet.enabled = true | .core.lease = {enabled: true, renew_seconds: 30, stale_seconds: 120}' >/tmp/config.json
docker exec -i fridolin-core sh -c 'cat >/data/config.json' </tmp/config.json
docker restart fridolin-core >/dev/null
until curl -fs -o /dev/null http://127.0.0.1:8765/health; do sleep .2; done
(while sleep .5; do docker logs -f --since 1s fridolin-core; done >>/var/log/core 2>&1 &)
echo "core $version runs, token $(docker exec fridolin-core cat /data/dashboard.token)"
