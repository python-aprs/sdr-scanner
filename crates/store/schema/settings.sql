CREATE TABLE channel_comments (
    id      INTEGER PRIMARY KEY,
    freq_hz INTEGER NOT NULL,
    text    TEXT    NOT NULL,
    at_ns   INTEGER NOT NULL,
    by      TEXT    NOT NULL
);
CREATE TABLE channel_entries (
    id         INTEGER PRIMARY KEY,
    profile    TEXT    NOT NULL,
    kind       TEXT    NOT NULL,
    freq_hz    INTEGER NOT NULL,
    entry      TEXT    NOT NULL,
    updated_ns INTEGER NOT NULL,
    updated_by TEXT    NOT NULL,
    UNIQUE (profile, kind, freq_hz)
);
CREATE TABLE channel_log (
    id      INTEGER PRIMARY KEY,
    profile TEXT    NOT NULL,
    freq_hz INTEGER NOT NULL,
    was_hz  INTEGER NOT NULL,
    before  TEXT,
    after   TEXT,
    at_ns   INTEGER NOT NULL,
    by      TEXT    NOT NULL
);
CREATE TABLE channel_overrides (
    freq_hz    INTEGER PRIMARY KEY,
    locked_out INTEGER,
    priority   INTEGER,
    updated_ns INTEGER NOT NULL,
    updated_by TEXT    NOT NULL
);
CREATE TABLE channel_profiles (
    profile   TEXT PRIMARY KEY,
    loaded_ns INTEGER NOT NULL
);
CREATE TABLE egress (
    month TEXT    NOT NULL,
    role  TEXT    NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (month, role)
);
CREATE TABLE nets (
    id              INTEGER PRIMARY KEY,
    name            TEXT    NOT NULL,
    is_net          INTEGER NOT NULL,
    days            INTEGER NOT NULL,
    start_min       INTEGER NOT NULL,
    minutes         INTEGER NOT NULL,
    freqs           TEXT    NOT NULL,
    talkgroup       INTEGER,
    auto_transcribe INTEGER NOT NULL DEFAULT 0,
    note            TEXT    NOT NULL DEFAULT '',
    updated_ns      INTEGER NOT NULL,
    updated_by      TEXT    NOT NULL
);
CREATE INDEX channel_comments_freq ON channel_comments(freq_hz);
