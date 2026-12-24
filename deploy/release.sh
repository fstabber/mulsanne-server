#!/usr/bin/env bash
# Runs a release: `release.sh <version>` with the image (`docker save`, gzipped)
# on stdin, or `release.sh <version> --loaded` if the VPS already has it.
#
# The deploy workflow's SSH key can run nothing but this (setup.sh), so the
# version arrives in SSH_ORIGINAL_COMMAND.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

if [ -n "${SSH_ORIGINAL_COMMAND:-}" ]; then
	version="$SSH_ORIGINAL_COMMAND" loaded=
else
	version="${1:-}" loaded="${2:-}"
fi
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "not a version: $version" >&2; exit 2; }

exec 9>.release.lock
flock -n 9 || { echo "another release is running" >&2; exit 1; }

[ "$loaded" = --loaded ] || gunzip | docker load
docker image inspect "mulsanne-server:$version" >/dev/null

previous="$(sed -n 's/^MULSANNE_VERSION=//p' .env)"
# Migrations run when the new version starts and are not undone, so keep a dump.
[ -z "$previous" ] || ./backup.sh --local

start() {
	sed -i "s/^MULSANNE_VERSION=.*/MULSANNE_VERSION=$1/" .env
	docker compose up -d --remove-orphans || return 1
	for _ in $(seq 30); do
		[ "$(curl -fsS --max-time 2 http://127.0.0.1:8080/v1/version 2>/dev/null)" != "$1" ] || return 0
		sleep 1
	done
	return 1
}

if start "$version"; then
	echo "running $version"
	exit 0
fi
echo "$version did not start:" >&2
docker compose logs --tail 30 api >&2
if [ -n "$previous" ] && [ "$previous" != "$version" ]; then
	if start "$previous"; then
		echo "back on $previous" >&2
	else
		echo "$previous does not start either; $version may have migrated the database (see backups/)" >&2
	fi
fi
exit 1
