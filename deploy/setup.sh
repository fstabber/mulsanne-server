#!/usr/bin/env bash
# Prepares a fresh Debian 13 VPS; run as root from a copy of this directory:
#   ./setup.sh '<public key of the deploy workflow>'
# Safe to run again, also to install changed files from this directory.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
key="${1:-}"
dir=/opt/mulsanne

export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -yq --no-install-recommends docker.io docker-cli docker-compose rclone curl ca-certificates unattended-upgrades

# Security updates every day; the "local" log driver rotates container logs.
cat >/etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
EOF
mkdir -p /etc/docker
if [ ! -e /etc/docker/daemon.json ]; then
	echo '{ "log-driver": "local" }' >/etc/docker/daemon.json
	systemctl restart docker
fi
systemctl enable -q --now docker

id deploy >/dev/null 2>&1 || useradd --create-home --shell /bin/bash deploy
usermod -aG docker deploy

install -d -o deploy -g deploy -m 750 "$dir"
install -o deploy -g deploy -m 644 compose.yml Caddyfile "$dir"
install -o deploy -g deploy -m 755 backup.sh release.sh "$dir"
if [ ! -e "$dir/.env" ]; then
	install -o deploy -g deploy -m 600 env.example "$dir/.env"
	sed -i "s/^POSTGRES_PASSWORD=.*/POSTGRES_PASSWORD=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')/" "$dir/.env"
fi

# The workflow's key can only start a release.
if [ -n "$key" ]; then
	install -d -o deploy -g deploy -m 700 /home/deploy/.ssh
	echo "restrict,command=\"$dir/release.sh\" $key" >/home/deploy/.ssh/authorized_keys
	chown deploy:deploy /home/deploy/.ssh/authorized_keys
	chmod 600 /home/deploy/.ssh/authorized_keys
fi

# Keys only; no passwords. Refused while root has no key, which would lock everyone out.
if [ -s /root/.ssh/authorized_keys ]; then
	printf 'PasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitRootLogin prohibit-password\n' \
		>/etc/ssh/sshd_config.d/00-keys-only.conf
	sshd -t && systemctl reload ssh
else
	echo "warning: root has no SSH key, so password sign-in stays on" >&2
fi

cat >/etc/systemd/system/mulsanne-backup.service <<EOF
[Unit]
Description=Back up the Mulsanne database
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User=deploy
ExecStart=$dir/backup.sh
EOF
cat >/etc/systemd/system/mulsanne-backup.timer <<'EOF'
[Unit]
Description=Back up the Mulsanne database every night

[Timer]
OnCalendar=*-*-* 03:30:00 UTC
Persistent=true

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable -q --now mulsanne-backup.timer
echo "ready; fill in $dir/.env"
