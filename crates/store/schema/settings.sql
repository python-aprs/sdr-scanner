CREATE TABLE channel_overrides (
    freq_hz    INTEGER PRIMARY KEY,
    locked_out INTEGER,
    priority   INTEGER,
    updated_ns INTEGER NOT NULL,
    updated_by TEXT    NOT NULL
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
