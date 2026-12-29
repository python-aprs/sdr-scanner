//! Editing the channel list: what each frequency is, with its history,
//! comments on frequencies, and the list as a file (see
//! [`scanner_store::channels`]).
//!
//! Someone with `channels.label` can say who is where, which changes nothing
//! about what is recorded; everything else takes `channels.edit`. An edit is
//! saved, then the running scanner takes the new list, then the recordings
//! already made take the new names.

use super::*;
use scanner_core::channels::{Change, Entry, ImportMode, Lists, MAX_ENTRIES};
use scanner_core::config::{ChannelPlan, ConfigFile, Profile, Slot, SlotOrigin, same_freq};
use scanner_store::channels::{Comment, Listed, Logged};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const COMMENT_MAX: usize = 1000;
/// Most comments on one frequency.
const COMMENTS_MAX: usize = 200;

fn bad(m: impl Into<Cow<'static, str>>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, m.into())
}

fn gone(what: &'static str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, what.into())
}

/// The list, the band it is for, and where it is kept.
#[derive(Clone)]
struct List {
    band: Arc<Profile>,
    settings: Arc<Settings>,
}

impl AppState {
    fn list(&self) -> Result<List, ApiError> {
        Ok(List {
            band: self.band.clone().ok_or(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "the channel list can't be changed on this scanner".into(),
            ))?,
            settings: self.settings()?,
        })
    }
}

/// Take the names out of `channels` that come from RepeaterBook, for visitors:
/// they see who it was only where something was heard (the live status and
/// the recordings name themselves).
pub(crate) async fn hide_repeaterbook(
    s: &AppState,
    channels: &mut [ChannelInfo],
) -> Result<(), ApiError> {
    let Ok(list) = s.list() else { return Ok(()) };
    let theirs = blocking(move || list.repeaterbook()).await?;
    for ch in channels {
        if theirs.contains(&(ch.freq_hz.round() as i64)) {
            ch.name = None;
            ch.sites.clear();
        }
    }
    Ok(())
}

impl List {
    fn entries(&self) -> Result<Vec<Listed>, ApiError> {
        self.settings
            .channels(&self.band.name)
            .map_err(settings_err)
    }

    /// The frequencies of RepeaterBook's repeaters, outputs and inputs.
    fn repeaterbook(&self) -> Result<Vec<i64>, ApiError> {
        let theirs = self.entries()?.into_iter().map(|l| l.entry);
        let theirs = theirs.filter(Entry::from_repeaterbook);
        Ok(theirs
            .flat_map(|e| [Some(e.freq_hz()), e.input_hz()])
            .flatten()
            .collect())
    }

    fn plan(&self, entries: Vec<Listed>) -> ChannelPlan {
        let lists: Lists = entries.into_iter().map(|l| l.entry).collect();
        self.band.with_lists(lists).channel_plan()
    }
}

/// The permissions of which any one is enough for a change.
fn needed(c: &Change) -> &'static [&'static str] {
    let labels = match (&c.before, &c.after) {
        (None, Some(a)) => a.only_labels(),
        (Some(b), Some(a)) => b.only_labels_differ(a),
        _ => false,
    };
    if labels {
        &[perm::CHANNELS_LABEL, perm::CHANNELS_EDIT]
    } else {
        &[perm::CHANNELS_EDIT]
    }
}

/// Save changes `make` works out from the list as it is, have the scanner
/// use them, and rename the recordings. Returns the changes made.
async fn change(
    s: &AppState,
    c: &Caller,
    client: &Client,
    make: impl FnOnce(&[Listed]) -> Result<Vec<Change>, ApiError> + Send + 'static,
) -> Result<Vec<Change>, ApiError> {
    let list = s.list()?;
    let one_at_a_time = s.list_edits.clone().lock_owned().await;
    let (perms, by) = (c.clone(), c.actor());
    let (changes, old, new) = blocking(move || {
        let was = list.entries()?;
        let changes = make(&was)?;
        for ch in &changes {
            perms.require_any(needed(ch))?;
            // Each transcript costs money, as with a net's.
            let on = |e: &Option<Entry>| e.as_ref().is_some_and(Entry::transcribes);
            if on(&ch.after) && !on(&ch.before) {
                perms.require(perm::TRANSCRIPTS_REQUEST)?;
            }
        }
        let added = changes.iter().filter(|c| c.before.is_none()).count();
        let removed = changes.iter().filter(|c| c.after.is_none()).count();
        if added > removed && was.len() + added - removed > MAX_ENTRIES {
            return Err(bad(format!("the list can have {MAX_ENTRIES} entries")));
        }
        list.settings
            .change_channels(&list.band.name, &changes, now_ns(), &by)
            .map_err(settings_err)?;
        let old = list.plan(was);
        let new = list.plan(list.entries()?);
        Ok((changes, old.slots, new.slots))
    })
    .await?;
    if changes.is_empty() {
        return Ok(changes);
    }
    let what = match &changes[..] {
        [one] => describe(one),
        many => format!("{} entries", many.len()),
    };
    s.audit(c, "channel_list_changed", &what, client);
    let renamed = renamed(&old, &new);
    let told = s
        .tell_scanner(|done| Control::Plan { plan: new, done })
        .await;
    drop(one_at_a_time);
    rename(s, renamed).await;
    told.map(|()| changes)
}

fn describe(c: &Change) -> String {
    match (&c.before, &c.after) {
        (None, Some(a)) => format!("added {}", a.title()),
        (Some(b), None) => format!("removed {}", b.title()),
        (Some(b), Some(a)) if b.title() != a.title() => {
            format!("{} is now {}", b.title(), a.title())
        }
        (_, Some(a)) => format!("edited {}", a.title()),
        (None, None) => String::new(),
    }
}

/// The frequencies whose recordings are named differently by `new` than by
/// `old`, with the slot that names them now.
fn renamed(old: &[Slot], new: &[Slot]) -> Vec<(f64, Option<Slot>)> {
    fn listed(plan: &[Slot]) -> impl Iterator<Item = &Slot> {
        plan.iter().filter(|s| s.origin != SlotOrigin::Grid)
    }
    let at = |plan: &[Slot], f: f64| listed(plan).find(|s| same_freq(s.freq, f)).cloned();
    let names = |s: &Option<Slot>| s.clone().map(|s| (s.name, s.sites));
    let mut out: Vec<(f64, Option<Slot>)> = listed(old)
        .filter(|s| at(new, s.freq).is_none())
        .map(|s| (s.freq, None))
        .collect();
    out.extend(listed(new).filter_map(|s| {
        let is = Some(s.clone());
        (names(&at(old, s.freq)) != names(&is)).then_some((s.freq, is))
    }));
    out
}

/// Give recordings the names the list has now. One frequency takes a moment,
/// a whole list on a full card minutes, which nobody waits for.
async fn rename(s: &AppState, freqs: Vec<(f64, Option<Slot>)>) {
    if freqs.is_empty() {
        return;
    }
    let state = s.clone();
    let work = tokio::task::spawn_blocking(move || {
        match state.index() {
            Ok(mut ix) => {
                for (f, slot) in freqs {
                    if let Err(e) = ix.rename_channel(f, slot.as_ref()) {
                        eprintln!("renaming recordings on {:.4} MHz: {e}", f / 1e6);
                    }
                }
            }
            Err(e) => eprintln!("renaming recordings: {}", e.1),
        }
        // Pages still open fetch the names again.
        state.channels_rev.fetch_add(1, Relaxed);
    });
    let _ = tokio::time::timeout(Duration::from_secs(5), work).await;
}

#[derive(Serialize)]
struct EntryJson {
    id: i64,
    entry: Entry,
    freq_hz: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_hz: Option<i64>,
    /// Send it back with an edit, so as not to undo someone else's.
    version: String,
    updated_ms: i64,
    /// Not shown to visitors.
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_by: Option<String>,
}

/// The channel list as it is edited (`GET /channels` is the frequencies the
/// scanner watches because of it), and what an entry leaves to the band.
pub(crate) async fn list_entries(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::CHANNELS_VIEW)?;
    let list = s.list()?;
    let names = c.signed_in();
    let v = blocking(move || {
        let entries: Vec<EntryJson> = list
            .entries()?
            .into_iter()
            // RepeaterBook's listings are for people with an account here.
            .filter(|l| names || !l.entry.from_repeaterbook())
            .map(|l| EntryJson {
                id: l.id,
                freq_hz: l.entry.freq_hz(),
                input_hz: l.entry.input_hz(),
                entry: l.entry,
                version: l.updated_ns.to_string(),
                updated_ms: l.updated_ns / 1_000_000,
                updated_by: names.then_some(l.updated_by),
            })
            .collect();
        let b = &list.band;
        Ok(serde_json::json!({
            "profile": b.name,
            "start": b.span.start,
            "stop": b.span.stop,
            "bandwidth": b.bandwidth,
            "deviation": b.deviation,
            "mode": b.mode,
            "entries": entries,
            "comments": list.settings.comment_counts().map_err(settings_err)?,
        }))
    })
    .await?;
    Ok(Json(v))
}

/// Tidy an entry someone wrote, and refuse it if it makes no sense here.
fn accept(mut e: Entry, band: &Profile) -> Result<Entry, ApiError> {
    e.tidy();
    e.check().and_then(|()| e.check_in(band)).map_err(bad)?;
    Ok(e)
}

/// Refuse `e` if another entry already has its frequency.
fn is_free(e: &Entry, others: &[Listed], not: Option<i64>) -> Result<(), ApiError> {
    match others
        .iter()
        .find(|o| Some(o.id) != not && o.entry.clashes(e))
    {
        Some(o) => Err(ApiError(
            StatusCode::CONFLICT,
            format!("{} is on that frequency already", o.entry.title()).into(),
        )),
        None => Ok(()),
    }
}

fn made(changes: Vec<Change>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "changes": changes }))
}

/// Guard for the start of a request that may change the list; [`needed`]
/// says what each change takes.
fn may_edit(c: &Caller, headers: &HeaderMap) -> Result<(), ApiError> {
    c.require_any(&[perm::CHANNELS_LABEL, perm::CHANNELS_EDIT])?;
    c.require_csrf(headers)
}

fn parse(v: serde_json::Value) -> Result<Entry, ApiError> {
    serde_json::from_value(v).map_err(|e| bad(e.to_string()))
}

pub(crate) async fn add_entry(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    may_edit(&c, &headers)?;
    let e = accept(parse(req)?, &s.list()?.band)?;
    change(&s, &c, &client, move |now| {
        is_free(&e, now, None)?;
        Ok(vec![Change {
            before: None,
            after: Some(e),
        }])
    })
    .await
    .map(made)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryEdit {
    entry: serde_json::Value,
    version: String,
}

pub(crate) async fn edit_entry(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
    Json(req): Json<EntryEdit>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    may_edit(&c, &headers)?;
    let band = s.list()?.band;
    let e = parse(req.entry)?;
    change(&s, &c, &client, move |now| {
        let old = now.iter().find(|l| l.id == id);
        let old = old.ok_or(gone("that entry isn't in the list any more"))?;
        if old.updated_ns.to_string() != req.version {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("{} has changed it since you opened it", old.updated_by).into(),
            ));
        }
        let e = accept(e, &band)?;
        old.entry.keeps_listing(&e).map_err(bad)?;
        if !e.clashes(&old.entry) {
            is_free(&e, now, Some(id))?;
        }
        if e.same(&old.entry) {
            return Ok(Vec::new());
        }
        Ok(vec![Change {
            before: Some(old.entry.clone()),
            after: Some(e),
        }])
    })
    .await
    .map(made)
}

pub(crate) async fn delete_entry(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::CHANNELS_EDIT, &headers)?;
    change(&s, &c, &client, move |now| {
        let old = now.iter().find(|l| l.id == id);
        let old = old.ok_or(gone("that entry isn't in the list any more"))?;
        Ok(vec![Change {
            before: Some(old.entry.clone()),
            after: None,
        }])
    })
    .await
    .map(made)
}

/// Query string of the history and the comments.
#[derive(Deserialize)]
pub(crate) struct AtParams {
    /// Hz, comma-separated (a repeater's output and input).
    freqs: Option<String>,
    /// Older than this change.
    before: Option<i64>,
    limit: Option<usize>,
}

impl AtParams {
    fn freqs(&self) -> Result<Vec<i64>, ApiError> {
        let text = self.freqs.as_deref().unwrap_or("");
        let list: Result<Vec<i64>, _> = text
            .split(',')
            .filter(|f| !f.is_empty())
            .take(8)
            .map(|f| f.trim().parse())
            .collect();
        list.map_err(|_| bad("freqs are in Hz"))
    }
}

#[derive(Serialize)]
struct LoggedJson {
    id: i64,
    #[serde(flatten)]
    change: Change,
    at_ms: i64,
    by: String,
}

/// Changes to the list, newest first, for those who can make some.
pub(crate) async fn channel_history(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<AtParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_any(&[perm::CHANNELS_LABEL, perm::CHANNELS_EDIT])?;
    let list = s.list()?;
    let freqs = p.freqs()?;
    let limit = p.limit.unwrap_or(20).clamp(1, 200);
    let items = blocking(move || {
        list.settings
            .channel_log(&list.band.name, &freqs, p.before, limit)
            .map_err(settings_err)
    })
    .await?;
    let next = (items.len() == limit).then(|| items.last().map(|l| l.id));
    let items: Vec<LoggedJson> = items
        .into_iter()
        .map(|l: Logged| LoggedJson {
            id: l.id,
            change: l.change,
            at_ms: l.at_ns / 1_000_000,
            by: l.by,
        })
        .collect();
    Ok(Json(
        serde_json::json!({ "items": items, "next_before": next.flatten() }),
    ))
}

/// Put back what a change changed. It takes what the opposite change would.
pub(crate) async fn undo_change(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    may_edit(&c, &headers)?;
    let list = s.list()?;
    let old = blocking(move || {
        let l = list.settings.channel_change(&list.band.name, id);
        l.map_err(settings_err)?.ok_or(gone("no such change"))
    })
    .await?;
    let back = Change {
        before: old.change.after,
        after: old.change.before,
    };
    change(&s, &c, &client, move |now| {
        let is_now = |e: &Entry| now.iter().any(|l| l.entry.same(e));
        let since = match (&back.before, &back.after) {
            (None, None) => true,
            (Some(b), _) if !is_now(b) => true,
            (None, Some(a)) => now.iter().any(|l| l.entry.clashes(a)),
            _ => false,
        };
        if since {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "it has been changed again since, so undo the later change first".into(),
            ));
        }
        Ok(vec![back])
    })
    .await
    .map(made)
}

#[derive(Serialize)]
pub(crate) struct CommentJson {
    id: i64,
    freq_hz: i64,
    text: String,
    at_ms: i64,
    /// Not shown to visitors.
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    /// Whether the caller may delete it.
    may_delete: bool,
}

fn may_delete(c: &Caller, m: &Comment) -> bool {
    c.has(perm::CHANNELS_EDIT)
        || (c.signed_in() && c.has(perm::CHANNELS_COMMENT) && m.by == c.actor())
}

fn comment_json(c: &Caller, m: Comment) -> CommentJson {
    CommentJson {
        may_delete: may_delete(c, &m),
        id: m.id,
        freq_hz: m.freq_hz,
        text: m.text,
        at_ms: m.at_ns / 1_000_000,
        by: c.signed_in().then_some(m.by),
    }
}

pub(crate) async fn list_comments(
    State(s): State<AppState>,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<AtParams>,
) -> Result<Json<Vec<CommentJson>>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require(perm::CHANNELS_VIEW)?;
    let settings = s.settings()?;
    let freqs = p.freqs()?;
    let all = blocking(move || settings.comments(&freqs).map_err(settings_err)).await?;
    Ok(Json(all.into_iter().map(|m| comment_json(&c, m)).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewComment {
    freq_hz: i64,
    text: String,
}

pub(crate) async fn add_comment(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Json(req): Json<NewComment>,
) -> Result<Json<CommentJson>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::CHANNELS_COMMENT, &headers)?;
    let text = req.text.trim().to_string();
    if text.is_empty() {
        return Err(bad("the comment is empty"));
    }
    if text.chars().count() > COMMENT_MAX {
        return Err(bad(format!("a comment can have {COMMENT_MAX} characters")));
    }
    let freq_hz = req.freq_hz;
    if !(100_000..=6_000_000_000).contains(&freq_hz) {
        return Err(bad("frequencies are in Hz"));
    }
    let settings = s.settings()?;
    let by = c.actor();
    let m = blocking(move || {
        if settings.comments(&[freq_hz]).map_err(settings_err)?.len() >= COMMENTS_MAX {
            return Err(bad("there are too many comments here already"));
        }
        settings
            .add_comment(freq_hz, &text, now_ns(), &by)
            .map_err(settings_err)
    })
    .await?;
    s.channels_rev.fetch_add(1, Relaxed);
    s.audit(
        &c,
        "channel_comment",
        &format!("{:.4} MHz", freq_hz as f64 / 1e6),
        &client,
    );
    Ok(Json(comment_json(&c, m)))
}

pub(crate) async fn delete_comment(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_any(&[perm::CHANNELS_COMMENT, perm::CHANNELS_EDIT])?;
    c.require_csrf(&headers)?;
    let settings = s.settings()?;
    let who = c.clone();
    let m = blocking(move || {
        let m = settings.comment(id).map_err(settings_err)?;
        let m = m.ok_or(gone("no such comment"))?;
        if !may_delete(&who, &m) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "that comment is someone else's".into(),
            ));
        }
        settings.delete_comment(id).map_err(settings_err)?;
        Ok(m)
    })
    .await?;
    s.channels_rev.fetch_add(1, Relaxed);
    s.audit(
        &c,
        "channel_comment_deleted",
        &format!("{:.4} MHz, by {}", m.freq_hz as f64 / 1e6, m.by),
        &client,
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `band` with the channel list `lists`, as a config file that `scanner
/// serve` or another scanner's Channels page loads. Repeaters from
/// RepeaterBook are left out.
pub fn to_toml(band: &Profile, lists: Lists) -> Result<String, String> {
    let (lists, left_out) = lists.without_repeaterbook();
    let p = band.with_lists(lists);
    let body = toml::to_string_pretty(&p.to_config()).map_err(|e| e.to_string())?;
    let note = match left_out {
        0 => String::new(),
        n => format!(
            "#\n# Left out: {n} repeaters from RepeaterBook, whose data may not be passed on.\n"
        ),
    };
    Ok(format!(
        "# The channel list of a scanner. Load it on the Channels page, with\n\
         # `scanner config import`, or as the --config of a new scanner. Comments,\n\
         # and lockouts and priorities set with the buttons, aren't in it.\n{note}\n{body}"
    ))
}

pub(crate) async fn export_channels(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    s.caller(&headers).await?.require(perm::CHANNELS_VIEW)?;
    let list = s.list()?;
    let name = format!("attachment; filename=\"{}.toml\"", list.band.name);
    let text = blocking(move || {
        let lists = list.entries()?.into_iter().map(|l| l.entry).collect();
        to_toml(&list.band, lists)
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "writing the file".into()))
    })
    .await?;
    let mut r = text.into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/toml; charset=utf-8"),
    );
    // A profile's name can be anything TOML takes; a header can't.
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&name).unwrap_or(HeaderValue::from_static(
            "attachment; filename=\"channels.toml\"",
        )),
    );
    Ok(r)
}

/// What loading `file` over `now` changes for `band`, and what of it was
/// left out.
pub fn import(
    band: &Profile,
    now: &[Entry],
    file: &ConfigFile,
    mode: ImportMode,
) -> Result<(Vec<Change>, Vec<String>), String> {
    let mut left_out = Vec::new();
    if !file.include.is_empty() {
        let files = file.include.join(", ");
        if mode == ImportMode::Replace {
            return Err(format!(
                "the file includes {files}, whose channels would be missing"
            ));
        }
        left_out.push(format!("what {files} has: load that file too"));
    }
    let from = file.profile_for(&band.name)?;
    let lists = file.lists(from).map_err(|e| e.to_string())?;
    let (mut changes, skipped) = Lists::import(now, lists, mode);
    left_out.extend(skipped);
    changes.retain(|c| match &c.after {
        Some(a) => match a.check_in(band) {
            Ok(()) => true,
            Err(e) => {
                left_out.push(format!("{}: {e}", a.title()));
                false
            }
        },
        None => true,
    });
    Ok((changes, left_out))
}

#[derive(Deserialize)]
pub(crate) struct ImportChannels {
    mode: ImportMode,
    /// Only say what would change.
    #[serde(default)]
    dry_run: bool,
}

/// Load channels from a config file.
pub(crate) async fn import_channels(
    State(s): State<AppState>,
    client: Client,
    headers: HeaderMap,
    UrlQuery(p): UrlQuery<ImportChannels>,
    text: String,
) -> Result<Json<serde_json::Value>, ApiError> {
    let c = s.caller(&headers).await?;
    c.require_write(perm::CHANNELS_EDIT, &headers)?;
    let list = s.list()?;
    let file = ConfigFile::parse(&text).map_err(|e| bad(e.to_string()))?;
    let left_out = Arc::new(Mutex::new(Vec::new()));
    let (band, out) = (list.band.clone(), left_out.clone());
    let make = move |now: &[Listed]| {
        let now: Vec<Entry> = now.iter().map(|l| l.entry.clone()).collect();
        let (changes, skipped) = import(&band, &now, &file, p.mode).map_err(bad)?;
        *out.lock().unwrap_or_else(|p| p.into_inner()) = skipped;
        Ok(changes)
    };
    let changes = if p.dry_run {
        blocking(move || make(&list.entries()?)).await?
    } else {
        change(&s, &c, &client, make).await?
    };
    let left_out = std::mem::take(&mut *left_out.lock().unwrap_or_else(|p| p.into_inner()));
    Ok(Json(
        serde_json::json!({ "changes": changes, "left_out": left_out }),
    ))
}
