CREATE TABLE sources (
    name       TEXT    PRIMARY KEY,
    rows       INTEGER NOT NULL,
    updated_ns INTEGER NOT NULL
);
CREATE TABLE talkgroups (
    source TEXT    NOT NULL,
    id     INTEGER NOT NULL,
    name   TEXT    NOT NULL,
    PRIMARY KEY (id, source)
);
CREATE TABLE users (
    id       INTEGER PRIMARY KEY,
    callsign TEXT    NOT NULL,
    name     TEXT,
    city     TEXT,
    state    TEXT,
    country  TEXT
);
CREATE INDEX users_callsign ON users(callsign COLLATE NOCASE);
