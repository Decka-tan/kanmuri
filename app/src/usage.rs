// Usage: each account's plan and how much of its limits is used,
// shown under its chip on the Accounts tab (the owner, 18 Nov 2026: "account
// ama AI usage itu harusnya 1 tab").
//
// - Claude Code: the plan from the account's `.credentials.json`; the usage
//   from api.anthropic.com/api/oauth/usage with its OAuth token, only while
//   the token is still valid. An expired token is refreshed the way Claude
//   Code does it (`refresh`); a login that can't be refreshed any more (signed
//   out, refresh token past its own expiry, or refused) shows the last usage
//   kept with "Login ended · sign in again", and is not asked again until the
//   slot signs in anew. Only the usage (no token) is kept, in
//   %APPDATA%\Kanmuri\usage.json.
// - Claude Desktop: its tokens stay in Electron's storage, untouched. Its
//   `config.json` names the account it last signed in with
//   (`lastKnownAccountUuid`); the Claude Code account with the same uuid lends
//   its plan and usage. A Claude Code slot's uuid comes from
//   api.anthropic.com/api/oauth/profile, asked with the slot's own token: the
//   `oauthAccount` in `.claude.json` is only a fallback until then, because
//   Claude Desktop's bundled Claude Code shares %USERPROFILE%\.claude.json and
//   writes its own account there while `.credentials.json` keeps another's token.
// - Codex: the `rate_limits` Codex writes into its newest session log
//   (`<CODEX_HOME>\sessions\**\*.jsonl`), read from the end of that file.
//
// A sweep runs when the Accounts tab opens (a background thread; no timer),
// and asks the network for an account at most once every five minutes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::accounts::Account;

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// Who a token belongs to (account uuid and e-mail).
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// The network is asked about an account at most this often.
const FETCH_EVERY_S: i64 = 5 * 60;
/// Codex's session logs are read from the end, at most this much.
const CODEX_TAIL: u64 = 512 * 1024;
/// Rows shown per account (the page must fit Mini Island's height).
pub const WINDOWS_MAX: usize = 3;

/// One limit window: "5-hour", 32 % used, resets at (unix seconds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub label: String,
    pub used: f32,
    pub resets_at: Option<i64>,
}

/// An account's plan and limits; `updated` is when the numbers were true (unix s, 0: never).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub plan: String,
    pub windows: Vec<Window>,
    pub updated: i64,
    /// The account these numbers are of (Claude Code's accountUuid). A slot
    /// signed in again as someone else drops them: never one account's usage
    /// under another's name (the owner, 19 Nov 2026: "misleading").
    pub account: String,
    /// The account's e-mail, from the profile endpoint ("" until asked).
    pub email: String,
    /// `account` came from the profile endpoint with this slot's own token,
    /// not from `.claude.json` (which Claude Desktop may have overwritten).
    /// False in a usage.json written before, so it is asked once.
    pub profile_verified: bool,
    /// Unix seconds until which `/api/oauth/usage` must not be asked again
    /// (from Anthropic's `Retry-After` header on HTTP 429). Persisted so
    /// restarts don't keep hammering a rate-limited account.
    pub retry_after: i64,
}

#[derive(Default)]
struct Store {
    /// By account id (Claude Code and Codex accounts).
    usage: HashMap<String, Usage>,
    /// Claude Code accounts whose token has run out.
    expired: HashMap<String, bool>,
    /// Claude Code accounts whose login can't be refreshed: id → the refresh
    /// token's fingerprint it was refused with (a new sign-in clears it).
    dead: HashMap<String, u64>,
    /// Claude Desktop account id → the Claude Code account id of the same login.
    linked: HashMap<String, String>,
    /// When the network was last asked about an account (unix s).
    asked: HashMap<String, i64>,
    /// When the profile endpoint was last asked about an account (unix s).
    profile_asked: HashMap<String, i64>,
    loaded: bool,
    running: bool,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn with_store<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(Store::default);
    if !s.loaded {
        s.loaded = true;
        if let Ok(b) = std::fs::read(cache_path()) {
            if let Ok(m) = serde_json::from_slice::<HashMap<String, Usage>>(&b) {
                s.usage = m;
            }
        }
    }
    f(s)
}

fn cache_path() -> PathBuf {
    crate::store::data_dir().join("usage.json")
}

pub fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn demo() -> bool {
    std::env::var_os("KANMURI_DEMO_USAGE").is_some()
}

// ── What the page shows ─────────────────────────────────────────────────────

/// One row on the page: "5-hour", 0.32, "32% used", "resets 22:00".
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    pub used: f32,
    pub used_text: String,
    pub resets: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub plan: String,
    pub rows: Vec<Row>,
    /// "Updated 18 min ago", a line per `\n`; empty when fresh.
    pub note: String,
}

/// A Claude Code login as the island sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Login {
    Valid,
    /// The access token ran out; the next online sweep refreshes it.
    Expired,
    /// Signed out, or the refresh token ran out or was refused: only signing
    /// in again (in a terminal: `claude` then /login) brings the numbers back.
    Ended,
}

/// What to show under an account's chip.
pub fn view(acc: &Account) -> View {
    if demo() {
        return demo_view(&acc.id);
    }
    let now = now_s();
    let offset = (crate::local_time::utc_offset_hours() * 3600.0) as i64;
    with_store(|s| {
        let id = if acc.service == "desktop" { s.linked.get(&acc.id).cloned().unwrap_or_default() } else { acc.id.clone() };
        let Some(u) = s.usage.get(&id) else { return View::default() };
        let login = if s.dead.contains_key(&id) {
            Login::Ended
        } else if s.expired.get(&id).copied().unwrap_or(false) {
            Login::Expired
        } else {
            Login::Valid
        };
        let codex = acc.service == "codex";
        make_view(u, login, codex, now, offset)
    })
}

fn make_view(u: &Usage, login: Login, codex: bool, now: i64, offset: i64) -> View {
    let rows = u.windows.iter().take(WINDOWS_MAX).map(|w| row(w, now, offset)).collect::<Vec<_>>();
    // No "Updated 18 min ago" (7 Dec 2026, the owner: "updated nya gausah").
    let mut note = String::new();
    // Not "Open Claude Code to refresh" (19 Dec 2026, the owner, from inside
    // Claude Code: "claude code lah ini"): Claude Desktop's Code tab signs in
    // on its own and never touches these terminal logins.
    if login == Login::Ended && !codex {
        note = "Login ended · sign in again".to_string();
    } else if login == Login::Expired && !codex {
        note = "Refreshing on next check".to_string();
    } else if !codex && u.retry_after > now && u.windows.is_empty() {
        let wait = wait_label(u.retry_after - now);
        let hint = format!("Rate limited · retry in {wait}");
        note = if note.is_empty() { hint } else { format!("{note}\n{hint}") };
    }
    View { plan: u.plan.clone(), rows, note }
}

fn wait_label(secs: i64) -> String {
    let m = ((secs.max(1) + 59) / 60).max(1);
    if m < 60 { format!("{m} min") } else { format!("{} h {} min", m / 60, m % 60) }
}

fn row(w: &Window, now: i64, offset: i64) -> Row {
    // Past its reset the window starts again from nothing.
    let reset_passed = w.resets_at.is_some_and(|r| r <= now);
    let used = if reset_passed { 0.0 } else { w.used.clamp(0.0, 100.0) };
    let resets = match w.resets_at {
        Some(_) if reset_passed => "reset".to_string(),
        Some(r) => format!("resets {}", when(r, now, offset)),
        None => String::new(),
    };
    Row { label: w.label.clone(), used: used / 100.0, used_text: format!("{}% used", used.round() as i64), resets }
}

/// "22:00" today, "Thu 22:00" within the week, "24 Nov" later (local time, 24-hour).
pub fn when(at: i64, now: i64, offset: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let local = at + offset;
    let day = local.div_euclid(86_400);
    let today = (now + offset).div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let hm = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    if day == today {
        hm
    } else if day > today && day - today < 7 {
        format!("{} {hm}", DAYS[day.rem_euclid(7) as usize])
    } else {
        let (_, m, d) = crate::local_time::add_days(1970, 1, 1, day);
        format!("{d} {}", MONTHS[(m as usize).saturating_sub(1) % 12])
    }
}

// ── Reading the sources ─────────────────────────────────────────────────────

/// Claude Code's `rateLimitTier` / `subscriptionType` as a badge: "Max 20x", "Max 5x", "Pro".
pub fn claude_plan(tier: &str, subscription: &str) -> String {
    // A Team or Enterprise seat says so (Claude Desktop shows "Team"), even
    // when its rate-limit tier reads like a Max one.
    let sub = subscription.to_ascii_lowercase();
    if sub == "team" || sub == "enterprise" {
        return title_case(subscription);
    }
    let t = tier.to_ascii_lowercase();
    if t.contains("max_20x") {
        return "Max 20x".into();
    }
    if t.contains("max_5x") {
        return "Max 5x".into();
    }
    title_case(subscription)
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn claude_label(key: &str) -> String {
    match key {
        "five_hour" => "5-hour".into(),
        "seven_day" => "Week · all models".into(),
        "seven_day_opus" => "Week · Opus".into(),
        "seven_day_sonnet" => "Week · Sonnet".into(),
        k => match k.strip_prefix("seven_day_") {
            Some(rest) => format!("Week · {}", title_case(&rest.replace('_', " "))),
            None => title_case(&k.replace('_', " ")),
        },
    }
}

/// The usage endpoint's answer: every object with a numeric `utilization`
/// (5-hour first, then the week, then the rest by name); nulls skipped.
pub fn parse_claude_usage(v: &Value) -> Vec<Window> {
    let Some(map) = v.as_object() else { return Vec::new() };
    let mut keys: Vec<&String> = map.keys().collect();
    let rank = |k: &str| match k {
        "five_hour" => 0,
        "seven_day" => 1,
        "seven_day_opus" => 2,
        "seven_day_sonnet" => 3,
        _ => 4,
    };
    keys.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.cmp(b)));
    keys.into_iter()
        .filter_map(|k| {
            let o = map.get(k)?.as_object()?;
            let used = o.get("utilization")?.as_f64()? as f32;
            let resets_at = o.get("resets_at").and_then(|x| x.as_str()).and_then(parse_iso);
            Some(Window { label: claude_label(k), used, resets_at })
        })
        .collect()
}

/// "2026-11-20T15:00:00.123+00:00" / "...Z" → unix seconds.
pub fn parse_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let mut d = date.split('-');
    let (y, mo, da): (i32, u32, u32) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    // The zone: Z, +hh:mm or -hh:mm after the time.
    let (time, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next().map(|x| x.split('.').next().unwrap_or("0").parse().unwrap_or(0)).unwrap_or(0);
    let off = match zone.chars().next() {
        Some(c @ ('+' | '-')) => {
            let z = &zone[1..];
            let (zh, zm) = z.split_once(':').unwrap_or((z.get(..2)?, z.get(2..).unwrap_or("0")));
            let o = zh.parse::<i64>().ok()? * 3600 + zm.parse::<i64>().unwrap_or(0) * 60;
            if c == '+' { o } else { -o }
        }
        _ => 0,
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    Some(crate::local_time::days_from_civil(y, mo, da) * 86_400 + h * 3600 + mi * 60 + sec - off)
}

/// A Codex window's length as a label: "5-hour", "Weekly", "30-day".
pub fn codex_label(minutes: i64) -> String {
    match minutes {
        10_080 => "Weekly".into(),
        m if m > 0 && m % 1440 == 0 => format!("{}-day", m / 1440),
        m if m > 0 && m % 60 == 0 => format!("{}-hour", m / 60),
        m => format!("{m}-min"),
    }
}

/// Codex's `rate_limits` object → plan and windows (primary, then secondary).
pub fn parse_codex_limits(rl: &Value) -> Option<Usage> {
    let rl = rl.as_object()?;
    let plan = rl.get("plan_type").and_then(|x| x.as_str()).map(title_case).unwrap_or_default();
    let windows = ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let w = rl.get(*k)?.as_object()?;
            let used = w.get("used_percent")?.as_f64()? as f32;
            let minutes = w.get("window_minutes").and_then(|x| x.as_i64()).unwrap_or(0);
            let resets_at = w.get("resets_at").and_then(|x| x.as_i64());
            Some(Window { label: codex_label(minutes), used, resets_at })
        })
        .collect();
    Some(Usage { plan, windows, updated: 0, ..Usage::default() })
}

fn find_rate_limits(v: &Value) -> Option<&Value> {
    match v {
        Value::Object(m) => {
            if let Some(rl) = m.get("rate_limits").filter(|x| x.is_object()) {
                return Some(rl);
            }
            m.values().find_map(find_rate_limits)
        }
        _ => None,
    }
}

/// The last `rate_limits` in a piece of a session log (lines, the first maybe cut).
pub fn last_codex_limits(text: &str) -> Option<Usage> {
    text.lines().rev().filter(|l| l.contains("\"rate_limits\"")).find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        parse_codex_limits(find_rate_limits(&v)?)
    })
}

/// The newest file in `<codex home>\sessions\YYYY\MM\DD\*.jsonl`: the last
/// year, month and day folders by name, then the newest file there.
fn newest_session(home: &Path) -> Option<PathBuf> {
    fn last_dir(p: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        v.sort();
        v.reverse();
        v
    }
    for y in last_dir(&home.join("sessions")) {
        for m in last_dir(&y) {
            for d in last_dir(&m) {
                let newest = std::fs::read_dir(&d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
                    .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                    .max();
                if let Some((_, p)) = newest {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn read_codex(home: &Path) -> Option<Usage> {
    use std::io::{Read, Seek, SeekFrom};
    let path = newest_session(home)?;
    let mut f = std::fs::File::open(&path).ok()?;
    let meta = f.metadata().ok()?;
    let len = meta.len();
    let start = len.saturating_sub(CODEX_TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(CODEX_TAIL).read_to_end(&mut buf).ok()?;
    let mut u = last_codex_limits(&String::from_utf8_lossy(&buf))?;
    u.updated = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(u)
}

/// `agy usage --json` output → windows (Gemini 5-hour, Gemini weekly, Claude/GPT weekly).
pub fn parse_antigravity_usage(v: &Value) -> Vec<Window> {
    let Some(groups) = v.get("command").and_then(|c| c.get("data")).and_then(|d| d.get("groups")).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut items: Vec<(u8, Window)> = Vec::new();
    for g in groups {
        let gname = g.get("name").and_then(Value::as_str).unwrap_or("");
        let is_gemini = gname.to_ascii_lowercase().contains("gemini");
        let Some(buckets) = g.get("buckets").and_then(Value::as_array) else { continue };
        for b in buckets {
            let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64) else { continue };
            let win = b.get("window").and_then(Value::as_str).unwrap_or("");
            let (rank, label) = match (is_gemini, win) {
                (true, "5h") => (0, "5-hour".to_string()),
                (true, "weekly") => (1, "Week · Gemini".to_string()),
                (false, "weekly") => (2, "Week · Claude/GPT".to_string()),
                (false, "5h") => (3, "5-hour · Claude/GPT".to_string()),
                _ => (4, format!("{gname} · {win}")),
            };
            let used = ((1.0 - rem) * 100.0).clamp(0.0, 100.0) as f32;
            let resets_at = b.get("reset_time").and_then(Value::as_str).and_then(parse_iso).filter(|&t| t > 0);
            items.push((rank, Window { label, used, resets_at }));
        }
    }
    items.sort_by_key(|(r, _)| *r);
    items.into_iter().map(|(_, w)| w).collect()
}

fn agy_exe() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("agy").join("bin").join("agy.exe");
        if p.is_file() {
            return p;
        }
    }
    let home_bin = home().join(".local").join("bin").join("agy.exe");
    if home_bin.is_file() {
        return home_bin;
    }
    PathBuf::from("agy")
}

/// Asks `agy usage --json` for the active Antigravity account's quota (no console window).
fn fetch_antigravity() -> Result<Vec<Window>, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(agy_exe())
        .args(["usage", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("agy failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("agy exited {}", out.status));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| "agy output not JSON".to_string())?;
    let w = parse_antigravity_usage(&v);
    if w.is_empty() { Err("agy returned no quota buckets".into()) } else { Ok(w) }
}

/// A Claude Code account's uuid, from `oauthAccount` in its `.claude.json`:
/// inside the config dir, or, for the default one (%USERPROFILE%\.claude),
/// next to it (%USERPROFILE%\.claude.json; the one inside has no account).
fn account_uuid(dir: &Path) -> Option<String> {
    let read = |p: PathBuf| -> Option<String> {
        let v: Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
        v.get("oauthAccount")?.get("accountUuid")?.as_str().map(str::to_string)
    };
    read(dir.join(".claude.json")).or_else(|| (dir == home().join(".claude")).then(|| read(home().join(".claude.json"))).flatten())
}

/// Claude Desktop's `config.json`: only `lastKnownAccountUuid` is taken.
fn desktop_uuid(config: &Path) -> Option<String> {
    let b = std::fs::read(config).ok()?;
    let v: Value = serde_json::from_slice(&b).ok()?;
    v.get("lastKnownAccountUuid")?.as_str().map(str::to_string)
}

/// What `.credentials.json` holds that the island needs. The token lives
/// only here, for the one request.
struct Creds {
    plan: String,
    token: String,
    expired: bool,
    /// No access token, no refresh token, or the refresh token past its own
    /// `refreshTokenExpiresAt` (Claude Code writes `loginEnded` then).
    ended: bool,
    /// Fingerprint of the refresh token (never the token itself).
    refresh_fp: u64,
}

fn fingerprint(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn read_creds(dir: &Path, now: i64) -> Option<Creds> {
    let b = std::fs::read(dir.join(".credentials.json")).ok()?;
    let v: Value = serde_json::from_slice(&b).ok()?;
    let o = v.get("claudeAiOauth")?;
    let s = |k: &str| o.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let expires_ms = o.get("expiresAt").and_then(|x| x.as_i64()).unwrap_or(0);
    let refresh_ms = o.get("refreshTokenExpiresAt").and_then(|x| x.as_i64()).unwrap_or(0);
    let (token, rt) = (s("accessToken"), s("refreshToken"));
    let expired = token.is_empty() || expires_ms / 1000 <= now + 30;
    let ended = token.is_empty() && rt.is_empty() || expired && (rt.is_empty() || (refresh_ms > 0 && refresh_ms / 1000 <= now));
    Some(Creds { plan: claude_plan(&s("rateLimitTier"), &s("subscriptionType")), token, expired, ended, refresh_fp: fingerprint(&rt) })
}

/// Claude Code's own OAuth client and token endpoint: the refresh it does itself.
/// Claude Code 2.x moved it to platform.claude.com (its `TOKEN_URL`, read from
/// claude.exe 19 Dec 2026); console.anthropic.com answered every refresh with
/// HTTP 400 from 15 Dec 2026.
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";

/// An expired token made fresh the way Claude Code does it, and written back
/// to the same `.credentials.json` (new access and refresh token, expiry),
/// so `claude` keeps working with what it finds there. The owner asked for
/// this on 18 Nov 2026: Claude Code inside Claude Desktop never refreshes the
/// terminal's token, so usage never showed. The file is replaced atomically;
/// tokens never reach a log. Returns the new access token; `Err(true)` when
/// the server refused the refresh token itself (HTTP 400/401: the login ended).
fn refresh(dir: &Path) -> Result<String, bool> {
    match refresh_io(dir) {
        Some(Ok(t)) => Ok(t),
        Some(Err(ended)) => Err(ended.unwrap_or(false)),
        None => Err(false),
    }
}

fn refresh_io(dir: &Path) -> Option<Result<String, Option<bool>>> {
    let path = dir.join(".credentials.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let refresh_token = v.get("claudeAiOauth")?.get("refreshToken")?.as_str()?.to_string();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .user_agent("kanmuri")
        .http_status_as_error(false)
        .build()
        .into();
    let body = serde_json::json!({ "grant_type": "refresh_token", "refresh_token": refresh_token, "client_id": CLIENT_ID });
    let mut r = agent.post(TOKEN_URL).header("Content-Type", "application/json").send(body.to_string()).ok()?;
    let status = r.status().as_u16();
    if !(200..300).contains(&status) {
        // The error code only ("invalid_grant"), never the body as a whole.
        let code = r.body_mut().with_config().limit(16 * 1024).read_to_string().ok().and_then(|b| serde_json::from_str::<Value>(&b).ok()).and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
        crate::store::log(&format!("usage: token refresh refused (HTTP {status} {code})"));
        return Some(Err(Some(status == 400 || status == 401)));
    }
    let answer: Value = serde_json::from_str(&r.body_mut().with_config().limit(64 * 1024).read_to_string().ok()?).ok()?;
    let access = answer.get("access_token")?.as_str()?.to_string();
    let o = v.get_mut("claudeAiOauth")?.as_object_mut()?;
    o.insert("accessToken".into(), Value::String(access.clone()));
    if let Some(rt) = answer.get("refresh_token").and_then(Value::as_str) {
        o.insert("refreshToken".into(), Value::String(rt.to_string()));
    }
    let expires_in = answer.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    o.insert("expiresAt".into(), Value::from((now_s() + expires_in) * 1000));
    let tmp = dir.join(format!(".credentials.json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&v).ok()?).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    crate::store::log("usage: refreshed a Claude Code token");
    Some(Ok(access))
}

#[derive(Debug, PartialEq)]
enum FetchErr {
    RateLimited(i64),
    Other(String),
}

impl std::fmt::Display for FetchErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchErr::RateLimited(s) => write!(f, "HTTP 429 (retry after {s}s)"),
            FetchErr::Other(e) => f.write_str(e),
        }
    }
}

/// GET the usage with the account's token. Errors never carry the token.
fn fetch(token: &str) -> Result<Value, FetchErr> {
    get_json(USAGE_URL, token)
}

/// GET who the token belongs to: (account uuid, e-mail).
fn fetch_profile(token: &str) -> Result<(String, String), String> {
    let v = get_json(PROFILE_URL, token).map_err(|e| e.to_string())?;
    parse_claude_profile(&v).ok_or_else(|| "profile without an account uuid".to_string())
}

/// The profile endpoint's answer: `account.uuid` (required) and `account.email`.
pub fn parse_claude_profile(v: &Value) -> Option<(String, String)> {
    let a = v.get("account")?;
    let uuid = a.get("uuid")?.as_str()?.trim();
    if uuid.is_empty() {
        return None;
    }
    let email = a.get("email").and_then(Value::as_str).unwrap_or("").to_string();
    Some((uuid.to_string(), email))
}

/// GET a JSON answer with an OAuth token. Errors never carry the token.
fn get_json(url: &str, token: &str) -> Result<Value, FetchErr> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent("kanmuri")
        .http_status_as_error(false)
        .build()
        .into();
    let mut r = agent
        .get(url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .call()
        .map_err(|e| FetchErr::Other(format!("request failed: {e}")))?;
    let status = r.status().as_u16();
    if status == 429 {
        let secs = r
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(FETCH_EVERY_S)
            .clamp(FETCH_EVERY_S, 24 * 3600);
        return Err(FetchErr::RateLimited(secs));
    }
    if !(200..300).contains(&status) {
        return Err(FetchErr::Other(format!("HTTP {status}")));
    }
    let body = r.body_mut().with_config().limit(256 * 1024).read_to_string().map_err(|e| FetchErr::Other(format!("read failed: {e}")))?;
    serde_json::from_str(&body).map_err(|_| FetchErr::Other("not JSON".to_string()))
}

fn dir_of(a: &Account) -> PathBuf {
    if !a.dir.is_empty() {
        return PathBuf::from(&a.dir);
    }
    match a.service.as_str() {
        "claude" => home().join(".claude"),
        "codex" => home().join(".codex"),
        // As accounts.rs keeps it: %USERPROFILE%\.accountdeck\desktop\<id>.
        "desktop" => home().join(".accountdeck").join("desktop").join(&a.id),
        _ => PathBuf::new(),
    }
}

/// Without a verified profile, `.claude.json` says who is in the slot (the
/// old way, kept for offline sweeps): another uuid there drops the numbers.
/// A verified slot ignores it (Claude Desktop may have written another
/// account there). Returns true when the numbers were dropped.
fn settle_unverified(u: &mut Usage, file_uuid: Option<&str>) -> bool {
    if u.profile_verified {
        return false;
    }
    let who = file_uuid.unwrap_or("");
    if u.account == who {
        return false;
    }
    if u.account.is_empty() && u.windows.is_empty() {
        u.account = who.to_string();
        return false;
    }
    *u = Usage { plan: std::mem::take(&mut u.plan), account: who.to_string(), ..Usage::default() };
    true
}

/// What the profile endpoint's answer did to a slot's usage.
#[derive(Debug, PartialEq)]
struct ProfileApplied {
    changed: bool,
    /// Another verified account in the slot: its numbers must be asked anew.
    refetch: bool,
}

/// The profile endpoint names the slot's account. A verified slot that now
/// names another account was signed in again: the old numbers go. An
/// unverified one keeps its numbers (they were asked with this same token)
/// and takes the uuid, which `.claude.json` may have had wrong.
fn apply_profile(u: &mut Usage, uuid: &str, email: &str) -> ProfileApplied {
    if u.account != uuid && u.profile_verified {
        *u = Usage { plan: std::mem::take(&mut u.plan), account: uuid.to_string(), email: email.to_string(), profile_verified: true, ..Usage::default() };
        return ProfileApplied { changed: true, refetch: true };
    }
    let changed = u.account != uuid || u.email != email || !u.profile_verified;
    u.account = uuid.to_string();
    u.email = email.to_string();
    u.profile_verified = true;
    ProfileApplied { changed, refetch: false }
}

/// Uuid → Claude Code account id; a verified slot wins over an unverified one.
fn add_uuid(map: &mut HashMap<String, (String, bool)>, uuid: &str, id: &str, verified: bool) {
    if uuid.is_empty() {
        return;
    }
    match map.get(uuid) {
        Some((_, true)) => {}
        Some((_, false)) if !verified => {}
        _ => {
            map.insert(uuid.to_string(), (id.to_string(), verified));
        }
    }
}

/// Each Claude Desktop account (id, `lastKnownAccountUuid`) → the Claude Code account of that uuid.
fn link_desktops(desktops: &[(String, Option<String>)], uuids: &HashMap<String, (String, bool)>) -> HashMap<String, String> {
    desktops.iter().filter_map(|(id, u)| Some((id.clone(), uuids.get(u.as_deref()?)?.0.clone()))).collect()
}

/// A Claude Code account's verified (uuid, e-mail), from the profile endpoint.
pub fn claude_identity(id: &str) -> Option<(String, String)> {
    with_store(|s| s.usage.get(id).filter(|u| u.profile_verified && !u.account.is_empty()).map(|u| (u.account.clone(), u.email.clone())))
}

/// Reads every account's plan and usage; asks the network (when `online`)
/// for the Claude Code accounts whose token is valid and whose usage is
/// five minutes old. Blocking: call it off the UI thread (a snapshot calls
/// it inline, offline).
pub fn sweep(accounts: &[Account], online: bool) {
    if demo() {
        return;
    }
    let now = now_s();
    let mut uuids: HashMap<String, (String, bool)> = HashMap::new();
    let mut changed = false;
    for a in accounts {
        let dir = dir_of(a);
        match a.service.as_str() {
            "claude" => {
                let file_uuid = account_uuid(&dir);
                let Some(c) = read_creds(&dir, now) else {
                    // Signed out: nothing of whoever was here before.
                    with_store(|s| s.usage.remove(&a.id));
                    add_uuid(&mut uuids, file_uuid.as_deref().unwrap_or(""), &a.id, false);
                    continue;
                };
                let (mut due, mut usage, profile_asked) = with_store(|s| {
                    s.expired.insert(a.id.clone(), c.expired);
                    // A new sign-in (another refresh token) lifts an earlier refusal.
                    if s.dead.get(&a.id).is_some_and(|fp| *fp != c.refresh_fp) {
                        s.dead.remove(&a.id);
                    }
                    if c.ended {
                        s.dead.insert(a.id.clone(), c.refresh_fp);
                    }
                    let u = s.usage.get(&a.id).cloned().unwrap_or_default();
                    let asked = s.asked.get(&a.id).copied().unwrap_or(0);
                    let pasked = s.profile_asked.get(&a.id).copied().unwrap_or(0);
                    (now >= u.retry_after && now - u.updated >= FETCH_EVERY_S && now - asked >= FETCH_EVERY_S, u, pasked)
                });
                // Offline only: fall back to `.claude.json` for unverified slots.
                // Online sweeps ask `/api/oauth/profile` first so a stale or
                // restored `.claude.json` never wipes cached windows.
                if !online && settle_unverified(&mut usage, file_uuid.as_deref()) {
                    with_store(|s| s.asked.remove(&a.id));
                    due = true;
                    changed = true;
                }
                if usage.plan != c.plan {
                    usage.plan = c.plan.clone();
                    changed = true;
                }
                // Asked when not verified yet, with every usage refresh, and when
                // `.claude.json` names someone else (maybe a new sign-in, maybe
                // Claude Desktop writing its own account): at most every 5 min.
                let suspect = usage.profile_verified && file_uuid.as_deref().is_some_and(|f| f != usage.account);
                let want_profile = online && (due || !usage.profile_verified || suspect) && now - profile_asked >= FETCH_EVERY_S;
                // Expired: made fresh first (Claude Desktop's Claude Code never does it).
                let mut c = c;
                let dead = with_store(|s| s.dead.contains_key(&a.id));
                if online && (due || want_profile) && c.expired && !dead {
                    match refresh(&dir) {
                        Ok(t) => {
                            c.token = t;
                            c.expired = false;
                            with_store(|s| s.expired.insert(a.id.clone(), false));
                        }
                        // Refused: not asked again every five minutes (it was, 15–19 Dec 2026).
                        Err(true) => {
                            with_store(|s| s.dead.insert(a.id.clone(), c.refresh_fp));
                        }
                        Err(false) => {}
                    }
                }
                if want_profile && !c.expired && !c.token.is_empty() {
                    with_store(|s| s.profile_asked.insert(a.id.clone(), now));
                    match fetch_profile(&c.token) {
                        Ok((uuid, email)) => {
                            let r = apply_profile(&mut usage, &uuid, &email);
                            changed |= r.changed;
                            if r.refetch {
                                with_store(|s| s.asked.remove(&a.id));
                                due = now >= usage.retry_after;
                            }
                        }
                        Err(e) => crate::store::log(&format!("usage: profile {} {e}", a.id)),
                    }
                }
                if online && due && now >= usage.retry_after && !c.expired && !c.token.is_empty() {
                    with_store(|s| s.asked.insert(a.id.clone(), now));
                    match fetch(&c.token) {
                        Ok(v) => {
                            usage.windows = parse_claude_usage(&v);
                            usage.updated = now;
                            usage.retry_after = 0;
                            changed = true;
                        }
                        Err(FetchErr::RateLimited(secs)) => {
                            usage.retry_after = now + secs;
                            changed = true;
                            crate::store::log(&format!("usage: {} HTTP 429 (retry after {secs}s)", a.id));
                        }
                        Err(e) => crate::store::log(&format!("usage: {} {e}", a.id)),
                    }
                }
                let key = if usage.account.is_empty() { file_uuid.clone().unwrap_or_default() } else { usage.account.clone() };
                add_uuid(&mut uuids, &key, &a.id, usage.profile_verified && !usage.account.is_empty());
                with_store(|s| s.usage.insert(a.id.clone(), usage));
            }
            "codex" => {
                if let Some(u) = read_codex(&dir) {
                    with_store(|s| s.usage.insert(a.id.clone(), u));
                }
            }
            "antigravity" => {
                if online && a.active {
                    let (due, mut usage) = with_store(|s| {
                        let u = s.usage.get(&a.id).cloned().unwrap_or_default();
                        let asked = s.asked.get(&a.id).copied().unwrap_or(0);
                        (now - u.updated >= FETCH_EVERY_S && now - asked >= FETCH_EVERY_S, u)
                    });
                    if due {
                        with_store(|s| s.asked.insert(a.id.clone(), now));
                        match fetch_antigravity() {
                            Ok(windows) => {
                                usage.windows = windows;
                                usage.updated = now;
                                changed = true;
                                with_store(|s| s.usage.insert(a.id.clone(), usage));
                            }
                            Err(e) => crate::store::log(&format!("usage: {} {e}", a.id)),
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let desktops: Vec<(String, Option<String>)> = accounts
        .iter()
        .filter(|a| a.service == "desktop")
        .map(|a| (a.id.clone(), desktop_uuid(&crate::accounts::desktop_config_path(&dir_of(a), a.active))))
        .collect();
    // Rebuilt each sweep: a link to an account that left goes with it.
    let linked = link_desktops(&desktops, &uuids);
    with_store(|s| s.linked = linked);
    if changed && online {
        save();
    }
}

/// Keeps Claude Code and Antigravity usage (no tokens; Codex is read from its logs each time).
fn save() {
    let map: HashMap<String, Usage> = with_store(|s| {
        s.usage.iter().filter(|(id, _)| s.expired.contains_key(*id) || id.starts_with("antigravity-")).map(|(k, v)| (k.clone(), v.clone())).collect()
    });
    let dir = crate::store::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!("usage.json.{}.tmp", std::process::id()));
    if let Ok(b) = serde_json::to_vec_pretty(&map) {
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, cache_path());
        }
    }
}

/// A sweep on a background thread unless one is running; `done` runs after it.
pub fn sweep_in_background(done: impl FnOnce() + Send + 'static) {
    if demo() || with_store(|s| std::mem::replace(&mut s.running, true)) {
        return;
    }
    std::thread::spawn(move || {
        sweep(&crate::accounts::load(), true);
        with_store(|s| s.running = false);
        done();
    });
}

// ── KANMURI_DEMO_USAGE ──────────────────────────────────────────────────────

fn demo_view(id: &str) -> View {
    let now = now_s();
    let offset = (crate::local_time::utc_offset_hours() * 3600.0) as i64;
    let w = |label: &str, used: f32, in_h: i64| Window { label: label.into(), used, resets_at: Some(now + in_h * 3600 + 1800) };
    let (u, expired) = match id {
        "desktop-partner" | "claude-partner" => (
            Usage { plan: "Max 20x".into(), windows: vec![w("5-hour", 32.0, 2), w("Week · all models", 58.0, 50), w("Week · Opus", 91.0, 50)], updated: now, ..Usage::default() },
            false,
        ),
        "desktop-daffa" | "claude-daffa" => (
            Usage { plan: "Max 5x".into(), windows: vec![w("5-hour", 4.0, 4), w("Week · all models", 77.0, 98)], updated: now - 18 * 60, ..Usage::default() },
            true,
        ),
        "codex-main" => (Usage { plan: "Plus".into(), windows: vec![w("5-hour", 12.0, 3), w("Weekly", 35.0, 120)], updated: now - 18 * 60, ..Usage::default() }, false),
        // Antigravity: three accounts, one spent (as the owner's 7 Dec 2026).
        "antigravity-ichirou-example-com" => (Usage { windows: vec![w("5-hour", 0.0, 4), w("Week · Gemini", 31.0, 100), w("Week · Claude/GPT", 0.0, 100)], updated: now, ..Usage::default() }, false),
        "antigravity-mihawk-example-com" => (Usage { windows: vec![w("5-hour", 100.0, 2), w("Week · Gemini", 25.0, 160), w("Week · Claude/GPT", 0.0, 160)], updated: now - 47 * 60, ..Usage::default() }, false),
        "antigravity-decka-example-com" => (Usage { windows: vec![w("5-hour", 82.0, 1), w("Week · Gemini", 64.0, 60), w("Week · Claude/GPT", 12.0, 60)], updated: now, ..Usage::default() }, false),
        _ => return View::default(),
    };
    make_view(&u, if expired { Login::Ended } else { Login::Valid }, id.starts_with("codex"), now, offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_usage_shows_what_is_there() {
        let v: Value = serde_json::from_str(
            r#"{"five_hour":{"utilization":32.0,"resets_at":"2026-11-18T15:00:00.123456+00:00"},
                "seven_day":{"utilization":58,"resets_at":"2026-11-20T15:00:00Z"},
                "seven_day_oauth_apps":null,
                "seven_day_opus":{"utilization":0.0,"resets_at":null},
                "extra_usage":{"is_enabled":false,"monthly_limit":null}}"#,
        )
        .unwrap();
        let w = parse_claude_usage(&v);
        assert_eq!(w.len(), 3);
        assert_eq!(w[0], Window { label: "5-hour".into(), used: 32.0, resets_at: Some(parse_iso("2026-11-18T15:00:00Z").unwrap()) });
        assert_eq!(w[1].label, "Week · all models");
        assert_eq!(w[2].label, "Week · Opus");
        assert_eq!(w[2].resets_at, None);
        assert!(parse_claude_usage(&Value::Null).is_empty());
    }

    #[test]
    fn iso_times() {
        let z = parse_iso("2026-11-18T15:00:00Z").unwrap();
        assert_eq!(z, crate::local_time::days_from_civil(2026, 11, 18) * 86_400 + 15 * 3600);
        assert_eq!(parse_iso("2026-11-18T22:00:00+07:00"), Some(z));
        assert_eq!(parse_iso("2026-11-18T10:00:00.5-05:00"), Some(z));
        assert_eq!(parse_iso("nope"), None);
    }

    #[test]
    fn plans() {
        assert_eq!(claude_plan("default_claude_max_20x", "max"), "Max 20x");
        assert_eq!(claude_plan("default_claude_max_5x", "team"), "Team", "a Team seat, as Claude Desktop says");
        assert_eq!(claude_plan("default_claude_ai", "pro"), "Pro");
    }

    #[test]
    fn codex_line() {
        let log = "{\"cut off\n{\"timestamp\":\"x\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"limit_id\":\"codex\",\"primary\":{\"used_percent\":35.0,\"window_minutes\":43200,\"resets_at\":1795590968},\"secondary\":{\"used_percent\":3.0,\"window_minutes\":300,\"resets_at\":1795500000},\"plan_type\":\"free\"}}}\n{\"type\":\"other\"}\n";
        let u = last_codex_limits(log).unwrap();
        assert_eq!(u.plan, "Free");
        assert_eq!(u.windows, vec![
            Window { label: "30-day".into(), used: 35.0, resets_at: Some(1795590968) },
            Window { label: "5-hour".into(), used: 3.0, resets_at: Some(1795500000) },
        ]);
        assert_eq!(codex_label(10_080), "Weekly");
        assert!(last_codex_limits("{\"rate_limits\":null}").is_none());
    }

    #[test]
    fn times_read_in_local_time() {
        let now = parse_iso("2026-11-18T08:00:00Z").unwrap(); // Wed 15:00 WIB
        let wib = 7 * 3600;
        assert_eq!(when(parse_iso("2026-11-18T15:00:00Z").unwrap(), now, wib), "22:00");
        assert_eq!(when(parse_iso("2026-11-20T15:00:00Z").unwrap(), now, wib), "Fri 22:00");
        assert_eq!(when(parse_iso("2026-11-30T15:00:00Z").unwrap(), now, wib), "30 Nov");
    }

    #[test]
    fn a_login_past_its_refresh_token_has_ended() {
        let root = std::env::temp_dir().join(format!("kanmuri-creds-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let w = |j: &str| std::fs::write(root.join(".credentials.json"), j).unwrap();
        let now = 1_000_000;
        // Valid.
        w(r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":2000000000,"subscriptionType":"max"}}"#);
        let c = read_creds(&root, now).unwrap();
        assert!(!c.expired && !c.ended);
        // Expired, refresh token still good (or without its own expiry): refreshable.
        w(r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1000,"refreshTokenExpiresAt":2000000000}}"#);
        let c = read_creds(&root, now).unwrap();
        assert!(c.expired && !c.ended);
        w(r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1000}}"#);
        assert!(!read_creds(&root, now).unwrap().ended);
        // Expired and the refresh token past its expiry (the Startup slot, 19 Dec 2026).
        w(r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1000,"refreshTokenExpiresAt":5000}}"#);
        assert!(read_creds(&root, now).unwrap().ended);
        // Signed out by Claude Code: both tokens blank, `loginEnded` (the Partner slot).
        w(r#"{"claudeAiOauth":{"accessToken":"","refreshToken":"","expiresAt":0,"loginEnded":"time_limit","subscriptionType":"max"}}"#);
        let c = read_creds(&root, now).unwrap();
        assert!(c.expired && c.ended);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_and_expired_notes() {
        let u = Usage { plan: "Max 20x".into(), windows: vec![Window { label: "5-hour".into(), used: 32.4, resets_at: Some(10_000) }], updated: 1000, ..Usage::default() };
        let v = make_view(&u, Login::Valid, false, 1000 + 60, 0);
        assert_eq!(v.note, "");
        assert_eq!(v.rows[0].used_text, "32% used");
        let v = make_view(&u, Login::Ended, false, 1000 + 18 * 60, 0);
        assert_eq!(v.note, "Login ended · sign in again");
        assert_eq!(make_view(&u, Login::Expired, false, 1000, 0).note, "Refreshing on next check");
        let v = make_view(&u, Login::Valid, false, 20_000, 0);
        assert_eq!(v.rows[0].used, 0.0, "past the reset");
        assert_eq!(v.rows[0].resets, "reset");
        let none = Usage { plan: "Max 5x".into(), windows: vec![], updated: 0, ..Usage::default() };
        assert_eq!(make_view(&none, Login::Ended, false, 1, 0).note, "Login ended · sign in again");
    }

    const PARTNER: &str = "cb724de4-5fcb-48f3-89dd-e9198871310a";
    const STARTUP: &str = "ac922c91-3138-402c-987c-c7afc34a01fe";

    fn win() -> Vec<Window> {
        vec![Window { label: "5-hour".into(), used: 32.0, resets_at: Some(10_000) }]
    }

    #[test]
    fn profile_answers() {
        let v: Value = serde_json::from_str(r#"{"account":{"uuid":"cb724de4-5fcb-48f3-89dd-e9198871310a","email":"p@x.com"},"organization":{"organization_type":"claude_max"}}"#).unwrap();
        assert_eq!(parse_claude_profile(&v), Some((PARTNER.into(), "p@x.com".into())));
        let v: Value = serde_json::from_str(r#"{"account":{"uuid":"u1"}}"#).unwrap();
        assert_eq!(parse_claude_profile(&v), Some(("u1".into(), String::new())), "no e-mail");
        for bad in [r#"{"account":{"email":"p@x.com"}}"#, r#"{"account":{"uuid":""}}"#, r#"{"account":{"uuid":null}}"#, r#"{"account":null}"#, "null"] {
            assert_eq!(parse_claude_profile(&serde_json::from_str(bad).unwrap()), None, "{bad}");
        }
    }

    #[test]
    fn old_usage_json_is_unverified() {
        let m: HashMap<String, Usage> = serde_json::from_str(r#"{"claude-default":{"plan":"Max 20x","windows":[],"updated":5,"account":"ac922c91-3138-402c-987c-c7afc34a01fe"}}"#).unwrap();
        let u = &m["claude-default"];
        assert_eq!(u.account, STARTUP);
        assert!(!u.profile_verified);
        assert_eq!(u.email, "");
    }

    #[test]
    fn verified_profile_beats_a_clobbered_claude_json() {
        let mut u = Usage { plan: "Max 20x".into(), windows: win(), updated: 100, account: PARTNER.into(), email: "p@x.com".into(), profile_verified: true, ..Usage::default() };
        assert!(!settle_unverified(&mut u, Some(STARTUP)), "Claude Desktop's account in .claude.json drops nothing");
        assert_eq!(u.account, PARTNER);
        assert_eq!(u.windows, win());
        // The profile still says Partner: nothing changes.
        assert_eq!(apply_profile(&mut u, PARTNER, "p@x.com"), ProfileApplied { changed: false, refetch: false });
        assert_eq!(u.windows, win());
    }

    #[test]
    fn unverified_cache_takes_the_profile_uuid_and_keeps_its_numbers() {
        // usage.json written before: .claude.json had Startup's uuid, the numbers were Partner's token's.
        let mut u = Usage { plan: "Max 20x".into(), windows: win(), updated: 100, account: STARTUP.into(), ..Usage::default() };
        assert!(!settle_unverified(&mut u, Some(STARTUP)));
        assert_eq!(apply_profile(&mut u, PARTNER, "p@x.com"), ProfileApplied { changed: true, refetch: false });
        assert_eq!((u.account.as_str(), u.email.as_str(), u.profile_verified), (PARTNER, "p@x.com", true));
        assert_eq!(u.windows, win());
        assert_eq!(u.updated, 100);
    }

    #[test]
    fn a_verified_slot_signed_in_again_drops_its_numbers() {
        let mut u = Usage { plan: "Max 20x".into(), windows: win(), updated: 100, account: PARTNER.into(), email: "p@x.com".into(), profile_verified: true, ..Usage::default() };
        assert_eq!(apply_profile(&mut u, STARTUP, "d@x.com"), ProfileApplied { changed: true, refetch: true });
        assert_eq!((u.account.as_str(), u.email.as_str(), u.profile_verified), (STARTUP, "d@x.com", true));
        assert!(u.windows.is_empty());
        assert_eq!(u.updated, 0);
    }

    #[test]
    fn unverified_slot_follows_claude_json_as_before() {
        let mut u = Usage::default();
        assert!(!settle_unverified(&mut u, Some(STARTUP)), "a first look takes the uuid");
        assert_eq!(u.account, STARTUP);
        u.windows = win();
        u.updated = 100;
        assert!(settle_unverified(&mut u, Some(PARTNER)), "another account in .claude.json drops the numbers");
        assert_eq!(u.account, PARTNER);
        assert!(u.windows.is_empty());
    }

    #[test]
    fn unverified_slot_cannot_take_a_verified_uuid() {
        let mut m = HashMap::new();
        add_uuid(&mut m, PARTNER, "claude-default", true);
        add_uuid(&mut m, PARTNER, "claude-other", false);
        assert_eq!(m[PARTNER], ("claude-default".to_string(), true));
        // The other order: the verified one takes it over.
        let mut m = HashMap::new();
        add_uuid(&mut m, STARTUP, "claude-default", false);
        add_uuid(&mut m, STARTUP, "claude-daffa-kyou-team", true);
        assert_eq!(m[STARTUP], ("claude-daffa-kyou-team".to_string(), true));
        add_uuid(&mut m, "", "x", true);
        assert!(!m.contains_key(""));
        let links = link_desktops(&[("desktop-partner".into(), Some(STARTUP.into())), ("desktop-none".into(), None), ("desktop-gone".into(), Some("zzz".into()))], &m);
        assert_eq!(links.len(), 1);
        assert_eq!(links["desktop-partner"], "claude-daffa-kyou-team");
    }

    /// A slot folder with a `.claude.json` naming `file_uuid` and a valid token.
    fn claude_slot(root: &Path, name: &str, file_uuid: &str) -> Account {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".claude.json"), format!(r#"{{"oauthAccount":{{"accountUuid":"{file_uuid}"}}}}"#)).unwrap();
        let exp = (now_s() + 3600) * 1000;
        std::fs::write(dir.join(".credentials.json"), format!(r#"{{"claudeAiOauth":{{"accessToken":"t","expiresAt":{exp},"rateLimitTier":"default_claude_max_20x","subscriptionType":"max"}}}}"#)).unwrap();
        Account { id: name.into(), service: "claude".into(), name: name.into(), active: false, dir: dir.to_string_lossy().into() }
    }

    fn desktop_slot(root: &Path, name: &str, uuid: &str) -> Account {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), format!(r#"{{"lastKnownAccountUuid":"{uuid}"}}"#)).unwrap();
        Account { id: name.into(), service: "desktop".into(), name: name.into(), active: false, dir: dir.to_string_lossy().into() }
    }

    #[test]
    fn sweep_links_desktop_by_verified_uuid_and_drops_stale_links() {
        let root = std::env::temp_dir().join(format!("kanmuri-usage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Both slots' .claude.json say Startup (Claude Desktop wrote the default one's).
        let partner = claude_slot(&root, "t-claude-partner", STARTUP);
        let startup = claude_slot(&root, "t-claude-startup", STARTUP);
        let desk = desktop_slot(&root, "t-desktop-partner", PARTNER);
        with_store(|s| {
            s.usage.insert(partner.id.clone(), Usage { plan: "Max 20x".into(), windows: win(), updated: now_s(), account: PARTNER.into(), email: "p@x.com".into(), profile_verified: true, ..Usage::default() });
        });
        let accounts = vec![partner.clone(), startup.clone(), desk.clone()];
        sweep(&accounts, false);
        with_store(|s| {
            let u = &s.usage[&partner.id];
            assert_eq!(u.account, PARTNER, "the verified uuid stays");
            assert_eq!(u.windows, win(), "and so do its numbers");
            assert_eq!(s.usage[&startup.id].account, STARTUP);
            assert_eq!(s.linked.get(&desk.id), Some(&partner.id));
        });
        assert_eq!(claude_identity(&partner.id), Some((PARTNER.into(), "p@x.com".into())));
        assert_eq!(claude_identity(&startup.id), None, "not verified yet");
        // Claude Desktop now signed in as someone no slot holds: the old link goes.
        std::fs::write(Path::new(&desk.dir).join("config.json"), r#"{"lastKnownAccountUuid":"someone-else"}"#).unwrap();
        sweep(&accounts, false);
        with_store(|s| assert_eq!(s.linked.get(&desk.id), None));
        with_store(|s| {
            for a in &accounts {
                s.usage.remove(&a.id);
                s.expired.remove(&a.id);
                s.dead.remove(&a.id);
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rate_limited_empty_shows_retry_note() {
        let u = Usage { plan: "Max 20x".into(), retry_after: 1000 + 45 * 60, ..Usage::default() };
        let v = make_view(&u, Login::Valid, false, 1000, 0);
        assert_eq!(v.note, "Rate limited · retry in 45 min");
        // Once cached windows exist, the bars stay shown without the empty-state rate-limit note.
        let u2 = Usage { windows: win(), updated: 1000, ..u };
        assert_eq!(make_view(&u2, Login::Valid, false, 1000 + 60, 0).note, "");
    }

    #[test]
    fn antigravity_usage_parses_agy_json() {
        let v: Value = serde_json::from_str(
            r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
                {"name":"Gemini Models","buckets":[
                    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.7047,"reset_time":"2026-12-13T04:38:04Z"},
                    {"id":"gemini-5h","window":"5h","remaining_fraction":0.126,"reset_time":"2026-12-07T11:56:40Z"}
                ]},
                {"name":"Claude and GPT models","buckets":[
                    {"id":"3p-weekly","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},
                    {"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}
                ]}
            ]}}}"#,
        )
        .unwrap();
        let w = parse_antigravity_usage(&v);
        assert_eq!(w.len(), 4);
        assert_eq!(w[0].label, "5-hour");
        assert!((w[0].used - 87.4).abs() < 0.1);
        assert_eq!(w[0].resets_at, parse_iso("2026-12-07T11:56:40Z"));
        assert_eq!(w[1].label, "Week · Gemini");
        assert!((w[1].used - 29.53).abs() < 0.1);
        assert_eq!(w[2].label, "Week · Claude/GPT");
        assert_eq!(w[2].used, 0.0);
        assert_eq!(w[2].resets_at, None, "epoch 0 means no active reset");
    }
}
