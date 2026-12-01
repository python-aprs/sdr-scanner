// sdr-scanner's wrapper around ft8_lib: decode one 15 s FT8 slot of audio
// in one call, with the callsign hash table kept per decoder (the library
// takes it as global callbacks), and an SNR estimate for each decode.
// Based on ft8_lib's demo/decode_ft8.c (MIT).

#include <math.h>
#include <stdlib.h>
#include <string.h>

#include <common/monitor.h>
#include <ft8/decode.h>
#include <ft8/encode.h>
#include <ft8/message.h>

#define HASH_SIZE       256
#define MAX_CANDIDATES  140
#define MIN_SCORE       10
#define LDPC_ITERATIONS 25
#define MAX_DECODED     50
// Hash table entries not seen for this many slots are forgotten.
#define HASH_MAX_AGE    40

#define FIELD_LEN 20

#define FT8S_SNR_CAL 0.0f

typedef struct
{
    char callsign[12];
    uint32_t hash; // 8 MSBs age, 22 LSBs hash
} hash_entry;

typedef struct
{
    monitor_t mon;
    hash_entry table[HASH_SIZE];
} ft8s_decoder;

// Must match `Raw` in src/ft8/mod.rs.
typedef struct
{
    char text[FTX_MAX_MESSAGE_LENGTH + 1];
    char field[FTX_MAX_MESSAGE_FIELDS][FIELD_LEN];
    uint8_t field_type[FTX_MAX_MESSAGE_FIELDS];
    uint8_t msg_type;
    uint8_t unpacked; // 1 when the message unpacked cleanly
    float freq_hz;    // audio frequency of tone 0
    float time_sec;   // start, from the first sample given
    float snr_db;     // in 2500 Hz, as WSJT-X reports it
    int32_t score;
} ft8s_result;

// The decoder whose table the hash callbacks use (set for one decode call).
static _Thread_local ft8s_decoder* current;

static void hash_age(ft8s_decoder* d)
{
    for (int i = 0; i < HASH_SIZE; ++i)
    {
        hash_entry* e = &d->table[i];
        if (e->callsign[0] == '\0')
            continue;
        uint8_t age = (uint8_t)(e->hash >> 24);
        if (age > HASH_MAX_AGE)
        {
            e->callsign[0] = '\0';
            e->hash = 0;
        }
        else
        {
            e->hash = (((uint32_t)age + 1u) << 24) | (e->hash & 0x3FFFFFu);
        }
    }
}

static void hash_add(const char* callsign, uint32_t hash)
{
    hash_entry* t = current->table;
    uint16_t hash10 = (hash >> 12) & 0x3FFu;
    int i = (hash10 * 23) % HASH_SIZE;
    for (int n = 0; n < HASH_SIZE && t[i].callsign[0] != '\0'; ++n)
    {
        if (((t[i].hash & 0x3FFFFFu) == hash) && strcmp(t[i].callsign, callsign) == 0)
        {
            t[i].hash &= 0x3FFFFFu; // seen again: age 0
            return;
        }
        i = (i + 1) % HASH_SIZE;
    }
    if (t[i].callsign[0] != '\0')
        return; // full
    strncpy(t[i].callsign, callsign, 11);
    t[i].callsign[11] = '\0';
    t[i].hash = hash;
}

static bool hash_lookup(ftx_callsign_hash_type_t type, uint32_t hash, char* callsign)
{
    hash_entry* t = current->table;
    uint8_t shift = (type == FTX_CALLSIGN_HASH_10_BITS) ? 12 : (type == FTX_CALLSIGN_HASH_12_BITS ? 10 : 0);
    uint16_t hash10 = (hash >> (12 - shift)) & 0x3FFu;
    int i = (hash10 * 23) % HASH_SIZE;
    for (int n = 0; n < HASH_SIZE && t[i].callsign[0] != '\0'; ++n)
    {
        if (((t[i].hash & 0x3FFFFFu) >> shift) == hash)
        {
            strcpy(callsign, t[i].callsign);
            return true;
        }
        i = (i + 1) % HASH_SIZE;
    }
    callsign[0] = '\0';
    return false;
}

static ftx_callsign_hash_interface_t hash_if = {
    .lookup_hash = hash_lookup,
    .save_hash = hash_add,
};

ft8s_decoder* ft8s_new(int sample_rate)
{
    ft8s_decoder* d = (ft8s_decoder*)calloc(1, sizeof(ft8s_decoder));
    if (d == NULL)
        return NULL;
    monitor_config_t cfg = {
        .f_min = 100,
        .f_max = 3100,
        .sample_rate = sample_rate,
        .time_osr = 2,
        .freq_osr = 2,
        .protocol = FTX_PROTOCOL_FT8,
    };
    monitor_init(&d->mon, &cfg);
    return d;
}

void ft8s_free(ft8s_decoder* d)
{
    if (d == NULL)
        return;
    monitor_free(&d->mon);
    free(d);
}

// Samples per call of monitor_process (one symbol).
int ft8s_block_size(const ft8s_decoder* d)
{
    return d->mon.block_size;
}

static float db_power(uint8_t v)
{
    return powf(10.0f, (v * 0.5f - 120.0f) / 10.0f);
}

// Mean noise power per waterfall bin, from the median bin (most bins hold
// only noise; the median of an exponential distribution is ln 2 of its mean).
static float noise_power(const ftx_waterfall_t* wf)
{
    uint32_t hist[256] = { 0 };
    size_t n = 0;
    // Bins well inside the receiver's passband (300-2700 Hz), away from
    // its filter skirts.
    int lo = (int)((300.0f - 100.0f) * FT8_SYMBOL_PERIOD);
    int hi = (int)((2700.0f - 100.0f) * FT8_SYMBOL_PERIOD);
    if (hi > wf->num_bins)
        hi = wf->num_bins;
    for (int row = 0; row < wf->num_blocks * wf->time_osr * wf->freq_osr; ++row)
    {
        const uint8_t* m = wf->mag + (size_t)row * wf->num_bins;
        for (int b = lo; b < hi; ++b)
            hist[m[b]]++;
        n += hi - lo;
    }
    size_t half = n / 2, acc = 0;
    int median = 0;
    for (int v = 0; v < 256; ++v)
    {
        acc += hist[v];
        if (acc > half)
        {
            median = v;
            break;
        }
    }
    return db_power((uint8_t)median) / 0.6931f;
}

// SNR in 2500 Hz: the decoded tones' power over the noise per bin, scaled
// from the bin's noise bandwidth (Hann, 1.5 bins) to 2500 Hz. On synthetic
// slots this reads within 1 dB of the true SNR; on ft8_lib's test
// recordings it averages 2 dB above WSJT-X's figures (SD 4.7 dB).
static float snr_db(const ft8s_decoder* d, const ftx_candidate_t* cand, const ftx_message_t* msg, float noise)
{
    const ftx_waterfall_t* wf = &d->mon.wf;
    uint8_t tones[FT8_NN];
    ft8_encode(msg->payload, tones);
    int offset = (cand->time_offset * wf->time_osr + cand->time_sub) * wf->freq_osr + cand->freq_sub;
    offset = offset * wf->num_bins + cand->freq_offset;
    double sum = 0;
    int n = 0;
    for (int k = 0; k < FT8_NN; ++k)
    {
        int block = cand->time_offset + k;
        if (block < 0 || block >= wf->num_blocks)
            continue;
        int bin = cand->freq_offset + tones[k];
        if (bin < 0 || bin >= wf->num_bins)
            continue;
        sum += db_power(wf->mag[offset + k * wf->block_stride + tones[k]]);
        ++n;
    }
    if (n == 0 || noise <= 0)
        return -30.0f;
    float ratio = (float)(sum / n) / noise - 1.0f;
    if (ratio < 1e-3f)
        ratio = 1e-3f;
    float bin_hz = 1.5f / (d->mon.symbol_period * wf->freq_osr);
    float snr = 10.0f * log10f(ratio) + 10.0f * log10f(bin_hz / 2500.0f) + FT8S_SNR_CAL;
    return snr < -30.0f ? -30.0f : snr;
}

// Decode `n` samples (up to one 15 s slot, starting at the slot boundary)
// into `out`; returns the number of messages written.
int ft8s_decode(ft8s_decoder* d, const float* signal, int n, ft8s_result* out, int max_out)
{
    monitor_t* mon = &d->mon;
    monitor_reset(mon);
    memset(mon->last_frame, 0, mon->nfft * sizeof(mon->last_frame[0]));
    for (int pos = 0; pos + mon->block_size <= n; pos += mon->block_size)
        monitor_process(mon, signal + pos);

    const ftx_waterfall_t* wf = &mon->wf;
    ftx_candidate_t cands[MAX_CANDIDATES];
    int num_cands = ftx_find_candidates(wf, MAX_CANDIDATES, cands, MIN_SCORE);
    float noise = noise_power(wf);

    ftx_message_t decoded[MAX_DECODED];
    bool used[MAX_DECODED] = { false };
    int count = 0;
    current = d;
    for (int c = 0; c < num_cands && count < max_out; ++c)
    {
        const ftx_candidate_t* cand = &cands[c];
        ftx_message_t msg;
        ftx_decode_status_t status;
        if (!ftx_decode_candidate(wf, cand, LDPC_ITERATIONS, &msg, &status))
            continue;
        // The same message found again from a neighbouring candidate.
        int h = msg.hash % MAX_DECODED;
        bool dup = false;
        int probes = 0;
        while (used[h] && probes < MAX_DECODED)
        {
            if (decoded[h].hash == msg.hash && memcmp(decoded[h].payload, msg.payload, sizeof(msg.payload)) == 0)
            {
                dup = true;
                break;
            }
            h = (h + 1) % MAX_DECODED;
            ++probes;
        }
        if (dup || used[h])
            continue;
        used[h] = true;
        decoded[h] = msg;

        ft8s_result* r = &out[count++];
        memset(r, 0, sizeof(*r));
        ftx_message_offsets_t offsets;
        ftx_message_rc_t rc = ftx_message_decode(&msg, &hash_if, r->text, &offsets);
        r->unpacked = rc == FTX_MESSAGE_RC_OK;
        r->msg_type = (uint8_t)ftx_message_get_type(&msg);
        for (int f = 0; f < FTX_MAX_MESSAGE_FIELDS; ++f)
        {
            r->field_type[f] = (uint8_t)offsets.types[f];
            int from = offsets.offsets[f];
            if (from < 0)
                continue;
            int to = (f + 1 < FTX_MAX_MESSAGE_FIELDS && offsets.offsets[f + 1] > 0)
                ? offsets.offsets[f + 1] - 1
                : (int)strlen(r->text);
            int len = to - from;
            if (len >= FIELD_LEN)
                len = FIELD_LEN - 1;
            if (len > 0)
                memcpy(r->field[f], r->text + from, len);
        }
        r->freq_hz = (mon->min_bin + cand->freq_offset + (float)cand->freq_sub / wf->freq_osr) / mon->symbol_period;
        r->time_sec = (cand->time_offset + (float)cand->time_sub / wf->time_osr) * mon->symbol_period;
        r->snr_db = snr_db(d, cand, &msg, noise);
        r->score = cand->score;
    }
    current = NULL;
    hash_age(d);
    return count;
}

// Tones (79, 0..7) for a message, for tests. Returns 0 on success.
int ft8s_encode(const char* text, uint8_t* tones)
{
    ftx_message_t msg;
    ftx_message_rc_t rc = ftx_message_encode(&msg, NULL, text);
    if (rc != FTX_MESSAGE_RC_OK)
        return (int)rc;
    ft8_encode(msg.payload, tones);
    return 0;
}
