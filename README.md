# mulsanne-server

Backend for Mulsanne's online features: lap rankings, live timing, friends, shared sessions and public profiles.

- `crates/api`: axum server (`mulsanne-server`)
- `crates/types`: shared request/response types and request signing (`mulsanne-api`)
- `migrations`: sqlx migrations, applied on startup

## Run

Needs Postgres 13+. Copy `.env.example` to `.env`, export the variables, then:

```bash
cargo run -p mulsanne-server
```

## Test

```bash
cargo test
```

Database tests are ignored by default; run them against a disposable database:

```bash
DATABASE_URL=postgres://mulsanne:mulsanne@localhost:5432/mulsanne_test cargo test -- --include-ignored
```

## Request signing

Requests made on a driver's behalf are signed with their Ed25519 key (public reads, like the leaderboards, aren't); see `crates/types/src/signing.rs`. The app (public repo) mirrors this in `src-tauri/src/online.rs`, and both test the same vector.

## Live timing

`/v1/live` relays live timing from the app to the viewer page at `mulsanne.xyz/live#<id>` (see `crates/api/src/live.rs`). The app opens a share (`POST /v1/live`) and pushes a JSON frame about once a second (`PUT /v1/live/{id}/frame`) plus the track outline when it changes (`PUT /v1/live/{id}/map`). Browsers read `GET /v1/live/{id}` and then follow `GET /v1/live/{id}/events` (server-sent events: `map`, `frame`, `end`). Those two routes allow any origin.

Frames are kept **in memory only**, so live timing needs a single machine: with more, a viewer and the driver's app can land on different ones. The `live_shares` table only records who owns each share, so after a restart or deploy the owner's next push brings the share back under the same link.

## Friends and sharing

There are no accounts: a driver is a key. Each audience is separate, and nothing moves from one to another on its own:

| Audience | What they see | Where |
| --- | --- | --- |
| Everyone | Ranked laps, with the driver's name or as Anonymous | `laps`, `/v1/leaderboards` |
| Everyone with the profile link | The ranked laps shown under the driver's name | `users.profile_id`, `/v1/profiles/{id}` |
| Friends | Shared sessions, records, and live timing opened to friends | `shared_sessions.friends`, `friend_records`, `live_shares.friends` |
| Anyone with a session's link | That session, without the driver's name | `shared_sessions.link_id`, `/v1/shared/{link}` |

- Friendships are mutual and start with a one-time invite (`/v1/invites`, `/v1/friends`); there is no search. Friends know each other by the friendship's id, never by user id.
- Shared sessions are deleted after 90 days (`sessions::SHARE_DAYS`); the app keeps the original.
- Don't mix ranked laps into anything friends see: among a few friends, an anonymous lap names its driver. For the same reason public reads give the day a lap was driven, not the time.

## Deploy

Production (`api.mulsanne.xyz`) runs on a VPS with Docker Compose: the server, Postgres and Caddy, from [`deploy/`](deploy). Testing (`fly.test.toml`, used by dev builds via `MULSANNE_API_URL`) runs on Fly.io; its secrets (`DATABASE_URL`, `S3_ENDPOINT`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`) are set with `fly secrets set`.

This repo is the only thing that deploys. GitHub Actions (`.github/workflows/ci.yml`):

- **Testing:** every push to `master` whose tests pass.
- **Production:** releases, via [release-please](https://github.com/googleapis/release-please) like the app. Use [conventional commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `feat!:`); release-please keeps a release PR open with the next version and changelog. Merging it tags the release and deploys it to production. Hotfixes go the same way.

`GET /v1/version` reports what's running: the release version in production, `testing-<commit>` on testing.

**Releasing with the app:** an app release checks that production is at least the version in the app's `src-tauri/min-server-version.txt` before it builds the installer. For a change both need:

1. Merge the server change; testing updates.
2. Test it with a dev build against testing.
3. Merge this repo's release PR; production updates.
4. Raise `min-server-version.txt` in the app if it needs the new API.
5. Release the app.

**Compatibility:** installed apps update at their own pace, so production must keep working for every released app version. Make API changes additive: new endpoints and optional fields, never removed or renamed ones.

Testing deploys with an app-scoped Fly deploy token, stored as a repository secret:

```bash
fly tokens create deploy -a mulsanne-api-test | gh secret set FLY_API_TOKEN_TESTING
```

Production deploys over SSH with the key in the secret `VPS_SSH_KEY`, checked against the host keys in the variable `VPS_KNOWN_HOSTS`. That key can only run `deploy/release.sh`.

After deploying, check `/healthz`, `/v1/version` and `/v1/ip`.

### The VPS

Everything is in `/opt/mulsanne`; settings and secrets are in its `.env` (see [`deploy/env.example`](deploy/env.example)). To set up a fresh Debian 13 VPS, or to install changes to the files in `deploy/`, copy that directory over and run it as root:

```bash
scp -r deploy root@api.mulsanne.xyz:/root/ && ssh root@api.mulsanne.xyz /root/deploy/setup.sh "'$(cat vps_deploy_key.pub)'"
```

On the VPS, in `/opt/mulsanne`:

```bash
docker compose logs -f api
docker compose exec api mulsanne-server tracks list
docker compose pull postgres caddy && docker compose up -d   # minor updates
```

The database is dumped every night (`backup.sh`): a week of dumps stays in `backups/`, a month in the bucket `BACKUP_S3_BUCKET`. `systemctl status mulsanne-backup` shows the last run. To restore a dump:

```bash
docker compose stop api
docker compose exec -T postgres pg_restore -U mulsanne -d mulsanne --clean --if-exists --no-owner --single-transaction < backups/<file>.dump
docker compose start api
```
