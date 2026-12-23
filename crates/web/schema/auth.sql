CREATE TABLE api_tokens (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_ns INTEGER NOT NULL,
    expires_ns INTEGER,
    last_used_ns INTEGER,
    revoked INTEGER NOT NULL DEFAULT 0
, user_id INTEGER REFERENCES users(id) ON DELETE CASCADE, scope TEXT);
CREATE TABLE audit (
    id INTEGER PRIMARY KEY,
    ts_ns INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL,
    client TEXT NOT NULL
);
CREATE TABLE group_perms (
    group_id INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    perm TEXT NOT NULL,
    PRIMARY KEY (group_id, perm)
);
CREATE TABLE groups (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT ''
);
CREATE TABLE node_codes (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    totp_secret BLOB NOT NULL,
    totp_last INTEGER NOT NULL,
    backup_secret BLOB NOT NULL,
    backup_next INTEGER NOT NULL,
    created_ns INTEGER NOT NULL
);
CREATE TABLE sessions (
    id_hash TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES "users"(id) ON DELETE CASCADE,
    csrf TEXT NOT NULL,
    created_ns INTEGER NOT NULL,
    last_seen_ns INTEGER NOT NULL
);
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE sites (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL,
    key_hash TEXT NOT NULL UNIQUE,
    created_ns INTEGER NOT NULL,
    last_seen_ns INTEGER,
    commands TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE user_groups (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    group_id INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, group_id)
);
CREATE TABLE user_perms (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    perm TEXT NOT NULL,
    PRIMARY KEY (user_id, perm)
);
CREATE TABLE "users" (
    id INTEGER PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    created_ns INTEGER NOT NULL
, news_seen TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'active', callsign TEXT NOT NULL DEFAULT '', note TEXT NOT NULL DEFAULT '', signed_up INTEGER NOT NULL DEFAULT 0, last_login_ns INTEGER);
