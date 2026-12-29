CREATE TABLE cw (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    text            TEXT    NOT NULL,
    wpm             REAL,
    tone_hz         REAL
);
CREATE TABLE data (
    id              INTEGER PRIMARY KEY,
    kind            TEXT    NOT NULL,
    mode            TEXT,
    start_ns        INTEGER NOT NULL,
    end_ns          INTEGER NOT NULL,
    freq_hz         REAL    NOT NULL,
    channel         TEXT,
    transmission_id INTEGER REFERENCES transmissions(id) ON DELETE CASCADE,
    text            TEXT,
    detail          TEXT,
    decoded_ns      INTEGER NOT NULL,
    file_path       TEXT,
    file_bytes      INTEGER
);
CREATE TABLE decode_jobs (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    status          TEXT    NOT NULL,
    backfill        INTEGER NOT NULL DEFAULT 0,
    queued_ns       INTEGER NOT NULL,
    done_ns         INTEGER,
    version         INTEGER NOT NULL DEFAULT 0,
    tries           INTEGER NOT NULL DEFAULT 0,
    error           TEXT
);
CREATE TABLE dmr_calls (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    timeslot        INTEGER,
    color_code      INTEGER,
    call_type       TEXT,
    src_id          INTEGER,
    dst_id          INTEGER,
    alias           TEXT,
    encrypted       INTEGER NOT NULL DEFAULT 0,
    amb_bytes       INTEGER
);
CREATE TABLE dstar_calls (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    my              TEXT,
    suffix          TEXT,
    your            TEXT,
    rpt1            TEXT,
    rpt2            TEXT,
    message         TEXT,
    amb_bytes       INTEGER
);
CREATE TABLE dtmf (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    digits          TEXT    NOT NULL
);
CREATE TABLE ft8 (
    id        INTEGER PRIMARY KEY,
    time_ns   INTEGER NOT NULL,
    freq_hz   REAL    NOT NULL,
    channel   TEXT,
    offset_hz REAL    NOT NULL,
    dt        REAL    NOT NULL,
    snr_db    REAL    NOT NULL,
    message   TEXT    NOT NULL,
    call_to   TEXT,
    call_de   TEXT,
    grid      TEXT,
    report    TEXT
);
CREATE TABLE packets (
    id      INTEGER PRIMARY KEY,
    time_ns INTEGER NOT NULL,
    freq_hz REAL    NOT NULL,
    channel TEXT,
    source  TEXT    NOT NULL,
    dest    TEXT    NOT NULL,
    path    TEXT    NOT NULL,
    text    TEXT    NOT NULL,
    raw     BLOB    NOT NULL
, ui INTEGER NOT NULL DEFAULT 1, modem TEXT);
CREATE TABLE qso_summaries (
    qso_id     INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    overs      INTEGER NOT NULL,
    model      TEXT,
    text       TEXT    NOT NULL,
    created_ns INTEGER NOT NULL
);
CREATE TABLE tones (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    tone            TEXT    NOT NULL
);
CREATE TABLE transcripts (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    status          TEXT    NOT NULL,
    follow          INTEGER NOT NULL DEFAULT 0,
    requested_ns    INTEGER NOT NULL,
    done_ns         INTEGER,
    model           TEXT,
    text            TEXT,
    segments        TEXT,
    error           TEXT
);
CREATE TABLE transmissions (
    id          INTEGER PRIMARY KEY,
    freq_hz     REAL    NOT NULL,
    channel     TEXT,
    origin      TEXT    NOT NULL,
    mode        TEXT    NOT NULL,
    start_ns    INTEGER NOT NULL,
    end_ns      INTEGER,
    audio_secs  REAL,
    signal_secs REAL,
    peak_snr_db REAL,
    mean_snr_db REAL,
    audio_rate  INTEGER NOT NULL,
    wav_path    TEXT    NOT NULL,
    wav_bytes   INTEGER,
    opus_path   TEXT,
    opus_bytes  INTEGER,
    status      TEXT    NOT NULL DEFAULT 'recording',
    starred     INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE ysf_calls (
    transmission_id INTEGER PRIMARY KEY REFERENCES transmissions(id) ON DELETE CASCADE,
    data_type       TEXT,
    src             TEXT,
    dst             TEXT,
    downlink        TEXT,
    uplink          TEXT,
    dg_id           INTEGER,
    amb_bytes       INTEGER
);
CREATE INDEX data_start ON data(start_ns);
CREATE INDEX data_transmission ON data(transmission_id);
CREATE INDEX decode_jobs_pending ON decode_jobs(status, backfill, queued_ns);
CREATE INDEX dmr_calls_dst ON dmr_calls(dst_id);
CREATE INDEX dmr_calls_src ON dmr_calls(src_id);
CREATE INDEX dstar_calls_my ON dstar_calls(my);
CREATE INDEX ft8_de ON ft8(call_de, time_ns);
CREATE INDEX ft8_time ON ft8(time_ns);
CREATE INDEX packets_time ON packets(time_ns);
CREATE INDEX transcripts_pending ON transcripts(status, requested_ns);
CREATE INDEX transmissions_freq ON transmissions(freq_hz, start_ns);
CREATE INDEX transmissions_start ON transmissions(start_ns);
CREATE INDEX ysf_calls_src ON ysf_calls(src);
