-- Friends, sessions shared with them or by link, and public profiles. Each
-- audience is separate: nothing here changes what the rankings show, and
-- ranked laps are never copied into what friends see.

-- Set while the driver has a public profile. The id is random, so turning the
-- profile off and on again gives it a new link.
ALTER TABLE users ADD COLUMN profile_id TEXT UNIQUE;

-- Open invites. Each works once; only a SHA-256 of its token is stored.
CREATE TABLE friend_invites (
    token_hash  BYTEA PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at  TIMESTAMPTZ NOT NULL
);

CREATE INDEX friend_invites_user ON friend_invites (user_id);

-- Always mutual, stored once per pair. Friends know each other by this id, so
-- user ids never leave the server.
CREATE TABLE friendships (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_a      UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    user_b      UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (user_a, user_b),
    CHECK (user_a < user_b)
);

CREATE INDEX friendships_b ON friendships (user_b);

-- Sessions shared with friends, by link, or both; deleted after they expire.
CREATE TABLE shared_sessions (
    -- Chosen by the app, so sharing a session again updates it.
    id          UUID PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    friends     BOOLEAN NOT NULL,
    -- The only secret in a public link; NULL when there is none.
    link_id     TEXT UNIQUE,
    started_at  TIMESTAMPTZ NOT NULL,
    -- `SessionSummary` and `[SharedLap]` of the `mulsanne-api` crate.
    summary     JSONB NOT NULL,
    laps        JSONB NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at  TIMESTAMPTZ NOT NULL,
    CHECK (friends OR link_id IS NOT NULL)
);

CREATE INDEX shared_sessions_user ON shared_sessions (user_id, started_at DESC);
CREATE INDEX shared_sessions_expiry ON shared_sessions (expires_at);

-- Best laps a driver shows their friends. Separate from `laps`: these are
-- never ranked, and ranking a lap doesn't add it here.
CREATE TABLE friend_records (
    user_id      UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    track        TEXT NOT NULL,
    car          TEXT NOT NULL,
    car_class    TEXT NOT NULL,
    veh_file     TEXT NOT NULL DEFAULT '',
    lap_time     DOUBLE PRECISION NOT NULL,
    s1           DOUBLE PRECISION,
    s2           DOUBLE PRECISION,
    s3           DOUBLE PRECISION,
    recorded_on  DATE NOT NULL,
    PRIMARY KEY (user_id, track, car)
);

CREATE INDEX friend_records_board ON friend_records (track, car_class);

-- Friends see this share while it is open; everyone else still needs the link.
ALTER TABLE live_shares ADD COLUMN friends BOOLEAN NOT NULL DEFAULT false;
