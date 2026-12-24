#!/usr/bin/env bash
# Dumps the database, keeps a week of dumps on the VPS and a month in object
# storage. mulsanne-backup.timer runs it every night. `--local` skips the upload.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
umask 077
set -a
# shellcheck disable=SC1091
. ./.env
set +a

mkdir -p backups
file="backups/mulsanne-$(date -u +%Y%m%dT%H%M%SZ).dump"
trap 'rm -f "$file.part"' EXIT
docker compose exec -T postgres pg_dump -U mulsanne -d mulsanne --format=custom >"$file.part"
# A dump that was cut short has no readable table of contents.
docker compose exec -T postgres pg_restore --list <"$file.part" >/dev/null
mv "$file.part" "$file"
find backups -name 'mulsanne-*.dump' -mtime +7 -delete
echo "saved $file ($(stat -c %s "$file") bytes)"

[ "${1:-}" != --local ] || exit 0

export RCLONE_CONFIG=/dev/null
export RCLONE_CONFIG_REMOTE_TYPE=s3 RCLONE_CONFIG_REMOTE_PROVIDER=Cloudflare RCLONE_CONFIG_REMOTE_NO_CHECK_BUCKET=true
# Debian's rclone checks uploads in a way R2 answers with an error; R2 already
# verifies the checksum sent with each upload.
export RCLONE_CONFIG_REMOTE_NO_HEAD=true
export RCLONE_CONFIG_REMOTE_REGION="${S3_REGION:-auto}"
export RCLONE_CONFIG_REMOTE_ENDPOINT="${BACKUP_S3_ENDPOINT:-$S3_ENDPOINT}"
export RCLONE_CONFIG_REMOTE_ACCESS_KEY_ID="${BACKUP_S3_ACCESS_KEY_ID:-$S3_ACCESS_KEY_ID}"
export RCLONE_CONFIG_REMOTE_SECRET_ACCESS_KEY="${BACKUP_S3_SECRET_ACCESS_KEY:-$S3_SECRET_ACCESS_KEY}"
remote="remote:${BACKUP_S3_BUCKET:?}/postgres"
rclone copy "$file" "$remote"
rclone delete --min-age 30d --include 'mulsanne-*.dump' "$remote"
echo "uploaded to $BACKUP_S3_BUCKET"
