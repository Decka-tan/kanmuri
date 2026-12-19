// Accounts: the Claude Desktop, Claude Code, Codex and Antigravity accounts, and the switch
// between them. Kanmuri does the switching itself (it used to ask NotchDeck, an
// AccountDeck fork, which is no longer needed); the accounts stay where
// NotchDeck kept them, %USERPROFILE%\.accountdeck (state.json and one folder per
// account), so nothing has to be set up again.
//
// How a switch works (as AccountDeck does it):
//  - Claude Code / Codex: each account has its own config folder. The active one
//    goes in the user variable CLAUDE_CONFIG_DIR / CODEX_HOME (the Main account
//    removes it: %USERPROFILE%\.claude / .codex). New terminals pick it up.
//  - Claude Desktop: its login lives in its data folder (cookie database and
//    config.json). Switching closes Claude, saves those files into the current
//    account's folder, puts the chosen account's back and opens Claude again.
//    "Local State" (the key that unlocks them on this Windows account) stays.
//  - Antigravity: its login is one Credential Manager entry, copied per
//    account and written back on a switch (see `mod antigravity`).
// Nothing is sent anywhere; tokens are never read out of their files.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub id: String,
    pub service: String,
    pub name: String,
    pub active: bool,
    /// Its config dir (CLAUDE_CONFIG_DIR, CODEX_HOME, Claude Desktop's saved login); empty: the default.
    pub dir: String,
}

/// The services shown, in order, with their titles.
pub const SERVICES: [(&str, &str); 4] = [("desktop", "Claude Desktop"), ("claude", "Claude Code"), ("codex", "Codex"), ("antigravity", "Antigravity")];

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// Where the accounts live: %USERPROFILE%\.accountdeck.
fn root() -> PathBuf {
    home().join(".accountdeck")
}

fn state_path() -> PathBuf {
    root().join("state.json")
}

/// KANMURI_DEMO_ACCOUNTS: made-up accounts, for snapshots of the Accounts tab.
fn demo() -> bool {
    std::env::var_os("KANMURI_DEMO_ACCOUNTS").is_some()
}

/// The Accounts tab shows once there are accounts to switch between.
pub fn installed() -> bool {
    demo() || state_path().exists()
}

/// The accounts in their saved order; empty when none are set up.
pub fn load() -> Vec<Account> {
    if demo() {
        return parse(DEMO);
    }
    std::fs::read(state_path()).map(|b| parse(&b)).unwrap_or_default()
}

const DEMO: &[u8] = br#"{"accounts":[
    {"id":"desktop-daffa","service":"desktop","name":"Daffa Max"},
    {"id":"desktop-partner","service":"desktop","name":"Partner Kyou Ultra"},
    {"id":"claude-partner","service":"claude","name":"Partner Area Ultra"},
    {"id":"claude-daffa","service":"claude","name":"Daffa Max"},
    {"id":"codex-main","service":"codex","name":"Main"},
    {"id":"antigravity-ichirou-example-com","service":"antigravity","name":"ichirou","email":"ichirou@example.com"},
    {"id":"antigravity-mihawk-example-com","service":"antigravity","name":"mihawk","email":"mihawk@example.com"},
    {"id":"antigravity-decka-example-com","service":"antigravity","name":"decka","email":"decka@example.com"}],
    "active":{"desktop":"desktop-partner","claude":"claude-partner","codex":"codex-main","antigravity":"antigravity-ichirou-example-com"}}"#;

pub fn parse(bytes: &[u8]) -> Vec<Account> {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return Vec::new() };
    let active = v.get("active");
    let Some(list) = v.get("accounts").and_then(|x| x.as_array()) else { return Vec::new() };
    list.iter()
        .filter_map(|a| {
            let id = a.get("id")?.as_str()?.to_string();
            let service = a.get("service")?.as_str()?.to_string();
            if !SERVICES.iter().any(|(s, _)| *s == service) {
                return None;
            }
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or(&id).to_string();
            let is_active = active.and_then(|m| m.get(&service)).and_then(|x| x.as_str()) == Some(id.as_str());
            let dir = a.get("dir").and_then(|x| x.as_str()).unwrap_or("").to_string();
            Some(Account { id, service, name, active: is_active, dir })
        })
        .collect()
}

/// A Claude Code config dir as one key: lower case, no trailing slash, and
/// the default (%USERPROFILE%\.claude, or no CLAUDE_CONFIG_DIR at all) as "".
pub fn norm_dir(dir: &str) -> String {
    let d = dir.trim().trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase();
    let default = home().join(".claude").to_string_lossy().trim_end_matches('\\').to_lowercase();
    if d == default { String::new() } else { d }
}

/// Claude Code's lit account is the one running sessions use (`in_use`,
/// their dirs as `norm_dir` writes them), not the one the last switch left
/// for new terminals: a terminal opened before a switch stays on the old
/// account. With no session heard from, the switch's choice stands.
pub fn with_claude_in_use(mut list: Vec<Account>, in_use: &[String]) -> Vec<Account> {
    if in_use.is_empty() {
        return list;
    }
    for a in list.iter_mut().filter(|a| a.service == "claude") {
        a.active = in_use.contains(&norm_dir(&a.dir));
    }
    list
}

/// A switch that closes something asks for a second click first: Claude
/// Desktop restarts, and a Claude Code switch closes the terminals running
/// Claude Code (they would stay on the old account). The line to ask with, or None.
pub fn needs_confirm(id: &str) -> Option<String> {
    let a = load().into_iter().find(|a| a.id == id && !a.active)?;
    match a.service.as_str() {
        "desktop" => Some("Click again to restart Claude".into()),
        "claude" => match claude_terminals().len() {
            0 => None,
            1 => Some("Click again: closes 1 Claude Code terminal".into()),
            n => Some(format!("Click again: closes {n} Claude Code terminals")),
        },
        "antigravity" => antigravity::running().then(|| "Click again to restart Antigravity".into()),
        _ => None,
    }
}

/// Shells Claude Code runs in, from (pid, parent pid, exe name): the parent of
/// each claude.exe when that parent is a shell. Claude Desktop is claude.exe
/// too, but started by Explorer, and the Claude Code inside it is started by
/// Desktop: neither has a shell parent, so neither is touched.
pub fn terminal_shells(procs: &[(u32, u32, String)]) -> Vec<u32> {
    const SHELLS: [&str; 8] = ["powershell.exe", "pwsh.exe", "cmd.exe", "bash.exe", "sh.exe", "zsh.exe", "fish.exe", "nu.exe"];
    let mut out: Vec<u32> = procs
        .iter()
        .filter(|(_, _, name)| name.eq_ignore_ascii_case("claude.exe"))
        .filter_map(|(_, ppid, _)| procs.iter().find(|(pid, _, _)| pid == ppid))
        .filter(|(_, _, name)| SHELLS.iter().any(|s| name.eq_ignore_ascii_case(s)))
        .map(|(pid, _, _)| *pid)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The shells running Claude Code now (Toolhelp: quick, no PowerShell).
fn claude_terminals() -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    let mut procs = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            procs.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    terminal_shells(&procs)
}

/// Closes the terminals running Claude Code: each shell with everything under
/// it (Claude Code, its tools), so the terminal tab closes. How many.
fn close_claude_terminals() -> usize {
    use std::os::windows::process::CommandExt;
    claude_terminals()
        .into_iter()
        .filter(|pid| {
            std::process::Command::new("taskkill.exe")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .status()
                .is_ok_and(|s| s.success())
        })
        .count()
}

/// VS Code's terminals take their variables from VS Code, read once when it
/// opened, so a new terminal there would still be on the old account. Its
/// `terminal.integrated.env.windows` sets the account for them (null for the
/// default: removes a CLAUDE_CONFIG_DIR VS Code may have started with). Only
/// settings files that are plain JSON are changed (a backup is kept the first
/// time); one with comments is left alone. How many were changed.
fn set_vscode_terminal_env(var: &str, value: Option<&str>) -> usize {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    ["Code", "Code - Insiders", "Cursor"]
        .iter()
        .map(|app| appdata.join(app).join("User").join("settings.json"))
        .filter(|p| p.exists())
        .filter(|p| {
            let Some(mut v) = std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return false };
            let Some(o) = v.as_object_mut() else { return false };
            let env = o.entry("terminal.integrated.env.windows").or_insert_with(|| Value::Object(Default::default()));
            let Some(env) = env.as_object_mut() else { return false };
            let new = value.map(|s| Value::String(s.to_string())).unwrap_or(Value::Null);
            if env.get(var) == Some(&new) {
                return false;
            }
            env.insert(var.to_string(), new);
            let backup = p.with_extension("json.bak-kanmuri");
            if !backup.exists() {
                let _ = std::fs::copy(p, &backup);
            }
            let mut out = Vec::new();
            let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b"    "));
            if serde::Serialize::serialize(&v, &mut ser).is_err() {
                return false;
            }
            let tmp = p.with_extension("json.kanmuri.tmp");
            std::fs::write(&tmp, &out).is_ok() && std::fs::rename(&tmp, p).is_ok()
        })
        .count()
}

/// Closes Claude Desktop and opens it again, so it reads chats copied into
/// its folders (it only lists them at start). Blocking: off the UI thread.
/// Does nothing when Claude isn't running.
pub fn restart_desktop() -> Result<bool, String> {
    match desktop::quit()? {
        None => Ok(false),
        exe => Ok(desktop::launch(exe.as_deref())),
    }
}

// ── Managing the accounts (Settings > Accounts) ─────────────────────────────
// What NotchDeck's window did: who each slot is signed in as, add, rename,
// remove, sign in. Tokens are never read out, shown or copied: only the
// account's e-mail and id that Claude Code / Codex keep beside them.

/// One account as Settings shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Managed {
    pub id: String,
    pub service: String,
    pub name: String,
    pub active: bool,
    pub is_default: bool,
    /// "someone@x.com", "Saved login", "Not signed in".
    pub signed_in_as: String,
    /// A warning: "Same account as Main" ("" for none).
    pub warning: String,
}

/// A Claude Desktop slot's `config.json`: the live one in Claude's data
/// folder for the active slot, the saved one in its folder otherwise.
pub fn desktop_config_path(dir: &Path, active: bool) -> PathBuf {
    if active { desktop::support().join("config.json") } else { dir.join("config.json") }
}

/// A Claude Code slot's (uuid, e-mail): the one its own token answers to
/// (usage.rs asks the profile endpoint) while it still has a token, else its
/// `.claude.json`, which Claude Desktop may have overwritten with another
/// account for the default slot.
fn claude_identity(id: &str, dir: &Path, is_default: bool) -> Option<(String, String)> {
    let signed_in = dir.join(".credentials.json").exists();
    signed_in.then(|| crate::usage::claude_identity(id)).flatten().or_else(|| claude_account(dir, is_default))
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// A Claude Code slot's account: (uuid, e-mail) from its `.claude.json`
/// (for the default one, %USERPROFILE%\.claude.json beside the folder).
fn claude_account(dir: &Path, is_default: bool) -> Option<(String, String)> {
    let v = read_json(&dir.join(".claude.json")).filter(|v| v.get("oauthAccount").is_some()).or_else(|| is_default.then(|| read_json(&home().join(".claude.json"))).flatten())?;
    let a = v.get("oauthAccount")?;
    Some((a.get("accountUuid")?.as_str()?.to_string(), a.get("emailAddress").and_then(|x| x.as_str()).unwrap_or("").to_string()))
}

/// A Codex slot's e-mail, from the id token's payload in `auth.json` (the
/// token itself is not kept or shown; an API key says so).
fn codex_account(dir: &Path) -> Option<String> {
    let v = read_json(&dir.join("auth.json"))?;
    if let Some(t) = v.get("tokens").and_then(|t| t.get("id_token")).and_then(|t| t.as_str()) {
        let payload = t.split('.').nth(1)?;
        let bytes = base64url(payload)?;
        let claims: Value = serde_json::from_slice(&bytes).ok()?;
        return claims.get("email").and_then(|e| e.as_str()).map(str::to_string);
    }
    v.get("OPENAI_API_KEY").and_then(|k| k.as_str()).filter(|k| !k.is_empty()).map(|_| "API key".to_string())
}

fn base64url(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = s.bytes().filter(|c| *c != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= val(*c)? << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// Every account with who it is signed in as, and a warning when two slots
/// of one app are the same account (two logins of one account: switching
/// between them changes nothing).
pub fn managed() -> Vec<Managed> {
    antigravity::capture();
    let Some(state) = read_json(&state_path()) else { return Vec::new() };
    let active = state.get("active").cloned().unwrap_or(Value::Null);
    let list = state.get("accounts").and_then(|l| l.as_array()).cloned().unwrap_or_default();
    let mut out: Vec<Managed> = Vec::new();
    let mut seen: Vec<(String, String, String)> = Vec::new(); // (service, account key, slot name)
    for a in &list {
        let (Some(id), Some(service)) = (a.get("id").and_then(|x| x.as_str()), a.get("service").and_then(|x| x.as_str())) else { continue };
        if !SERVICES.iter().any(|(s, _)| *s == service) {
            continue;
        }
        let name = a.get("name").and_then(|x| x.as_str()).unwrap_or(id).to_string();
        let is_default = a.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false);
        let is_active = active.get(service).and_then(|x| x.as_str()) == Some(id);
        let dir = account_dir(a, id);
        let (signed_in_as, key) = match service {
            "claude" => match claude_identity(id, &dir, is_default) {
                Some((uuid, email)) => (if email.is_empty() { "Signed in".to_string() } else { email }, Some(uuid)),
                None => ("Not signed in".to_string(), None),
            },
            "codex" => match codex_account(&dir) {
                Some(e) => (e.clone(), Some(e)),
                None => ("Not signed in".to_string(), None),
            },
            "antigravity" => {
                let email = a.get("email").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let shown = if !antigravity::has_saved(id) {
                    "No saved login".to_string()
                } else if is_active {
                    format!("Open in Antigravity now · {email}")
                } else {
                    email.clone()
                };
                (shown, Some(email).filter(|e| !e.is_empty()))
            }
            _ => {
                let uuid = desktop::account_uuid(&desktop_config_path(&dir, is_active));
                let has = if is_active { desktop::has_login(&desktop::support()) } else { desktop::slot_has_login(&dir) };
                (if has { if is_active { "Open in Claude now".into() } else { "Saved login".into() } } else { "Sign in after switching".to_string() }, uuid)
            }
        };
        let warning = match &key {
            Some(k) => seen.iter().find(|(s, kk, _)| s == service && kk == k).map(|(_, _, other)| format!("Same account as {other}")).unwrap_or_default(),
            None => String::new(),
        };
        if let Some(k) = key {
            seen.push((service.to_string(), k, name.clone()));
        }
        out.push(Managed { id: id.to_string(), service: service.to_string(), name, active: is_active, is_default, signed_in_as, warning });
    }
    // A Claude Desktop slot is known by the Claude Code account with its uuid: show that e-mail.
    let emails: Vec<(String, String)> = list
        .iter()
        .filter(|a| a.get("service").and_then(|x| x.as_str()) == Some("claude"))
        .filter_map(|a| {
            let id = a.get("id")?.as_str()?;
            claude_identity(id, &account_dir(a, id), a.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false))
        })
        .collect();
    for m in out.iter_mut().filter(|m| m.service == "desktop") {
        let a = list.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(m.id.as_str()));
        let dir = a.map(|a| account_dir(a, &m.id)).unwrap_or_default();
        if let Some(u) = desktop::account_uuid(&desktop_config_path(&dir, m.active)) {
            if let Some((_, e)) = emails.iter().find(|(uu, e)| *uu == u && !e.is_empty()) {
                m.signed_in_as = format!("{} · {e}", m.signed_in_as);
            }
        }
    }
    out
}

/// A Claude Code account's folders for Send setup: its config folder and
/// its `.claude.json` (beside the folder for the default one).
pub fn claude_slot(id: &str) -> Option<crate::setup::Slot> {
    let state = read_json(&state_path())?;
    let a = state.get("accounts")?.as_array()?.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(id))?.clone();
    if a.get("service").and_then(|x| x.as_str()) != Some("claude") {
        return None;
    }
    let is_default = a.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false);
    let dir = account_dir(&a, id);
    let state_file = if is_default { home().join(".claude.json") } else { dir.join(".claude.json") };
    Some(crate::setup::Slot { dir, state: state_file })
}

/// Changes the state file: `f` gets its accounts list and active map.
fn edit_state(f: impl FnOnce(&mut Vec<Value>, &mut serde_json::Map<String, Value>) -> Result<(), String>) -> Result<(), String> {
    let path = state_path();
    let mut state: Value = read_json(&path).unwrap_or_else(|| serde_json::json!({ "accounts": [], "active": {} }));
    let mut list = state.get("accounts").and_then(|l| l.as_array()).cloned().unwrap_or_default();
    let mut active = state.get("active").and_then(|a| a.as_object()).cloned().unwrap_or_default();
    f(&mut list, &mut active)?;
    state["accounts"] = Value::Array(list);
    state["active"] = Value::Object(active);
    std::fs::create_dir_all(root()).map_err(|e| e.to_string())?;
    write_state(&path, &state)
}

pub fn rename(id: &str, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a name, please".into());
    }
    edit_state(|list, _| {
        let a = list.iter_mut().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(id)).ok_or("no such account")?;
        a["name"] = Value::String(name.to_string());
        Ok(())
    })
}

/// A new slot for `service` named `name`: its own folder; returns its id.
/// Claude Code / Codex then sign in (`sign_in`); Claude Desktop signs in
/// after switching to it.
pub fn add(service: &str, name: &str) -> Result<String, String> {
    let name = name.trim();
    if service == "antigravity" {
        return Err("an Antigravity account is added by signing in to it (add_antigravity)".into());
    }
    if name.is_empty() || !SERVICES.iter().any(|(s, _)| *s == service) {
        return Err("a name, please".into());
    }
    let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let slug = if slug.is_empty() { "account".to_string() } else { slug };
    let mut new_id = String::new();
    edit_state(|list, _| {
        let taken = |id: &str| list.iter().any(|a| a.get("id").and_then(|x| x.as_str()) == Some(id));
        let mut id = format!("{service}-{slug}");
        let mut n = 2;
        while taken(&id) {
            id = format!("{service}-{slug}-{n}");
            n += 1;
        }
        let dir = root().join(service).join(&id);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        list.push(serde_json::json!({ "id": id, "service": service, "name": name, "isDefault": false, "dir": dir.to_string_lossy() }));
        new_id = id;
        Ok(())
    })?;
    Ok(new_id)
}

/// Takes a slot off the list. Its folder is moved aside to
/// .accountdeck\_removed (not deleted), so a login is never lost by a click.
/// Not the Main ones, nor Claude Desktop's slot in use.
pub fn remove(id: &str) -> Result<(), String> {
    let mut gone: Option<PathBuf> = None;
    edit_state(|list, active| {
        let i = list.iter().position(|a| a.get("id").and_then(|x| x.as_str()) == Some(id)).ok_or("no such account")?;
        let a = list[i].clone();
        if a.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false) {
            return Err("the Main account stays".into());
        }
        let service = a.get("service").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if service == "desktop" && active.get("desktop").and_then(|x| x.as_str()) == Some(id) {
            return Err("switch Claude to another account first".into());
        }
        // The signed-in one would come straight back (its login is captured on sight).
        if service == "antigravity" && active.get("antigravity").and_then(|x| x.as_str()) == Some(id) {
            return Err("switch Antigravity to another account first".into());
        }
        gone = Some(account_dir(&a, id));
        list.remove(i);
        if active.get(&service).and_then(|x| x.as_str()) == Some(id) {
            if let Some(main) = list.iter().find(|x| x.get("service").and_then(|s| s.as_str()) == Some(service.as_str()) && x.get("isDefault").and_then(|d| d.as_bool()).unwrap_or(false)) {
                active.insert(service.clone(), main.get("id").cloned().unwrap_or(Value::Null));
            }
        }
        Ok(())
    })?;
    if let Some(dir) = gone.filter(|d| d.exists() && d.starts_with(root())) {
        let aside = root().join("_removed");
        let _ = std::fs::create_dir_all(&aside);
        let stamp = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = std::fs::rename(&dir, aside.join(format!("{}-{stamp}", dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())));
    }
    Ok(())
}

/// Opens a terminal signed in as nobody yet, its config folder set to the
/// slot's, running the app's own login (Claude Code: /login, Codex: login).
/// The user finishes it there; nothing of it passes through Kanmuri.
pub fn sign_in(id: &str) -> Result<(), String> {
    let state = read_json(&state_path()).ok_or("no accounts set up")?;
    let a = state.get("accounts").and_then(|l| l.as_array()).and_then(|l| l.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(id))).cloned().ok_or("no such account")?;
    let service = a.get("service").and_then(|x| x.as_str()).unwrap_or("");
    let is_default = a.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false);
    let dir = account_dir(&a, id);
    let (var, run) = match service {
        "claude" => ("CLAUDE_CONFIG_DIR", "claude /login"),
        "codex" => ("CODEX_HOME", "codex login"),
        "antigravity" => return Err("Antigravity signs in in its own app".into()),
        _ => return Err("Claude Desktop signs in after switching to it".into()),
    };
    let name = a.get("name").and_then(|x| x.as_str()).unwrap_or(id).replace(['"', '&', '|', '<', '>', '^', '%'], " ");
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/k", &format!("title Sign in: {name} & echo Sign in as \"{name}\", then type /exit. & {run}")]);
    if is_default {
        cmd.env_remove(var);
    } else {
        cmd.env(var, &dir);
    }
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0000_0010) // CREATE_NEW_CONSOLE
        .current_dir(home())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Switches to the account. Blocking (a Claude Desktop switch takes several
/// seconds): call it off the UI thread. Returns a short line for the island.
pub fn switch(id: &str) -> Result<String, String> {
    if demo() {
        return Err("demo accounts".into());
    }
    let path = state_path();
    let mut state: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or("no accounts set up")?;
    let acc = state
        .get("accounts")
        .and_then(|l| l.as_array())
        .and_then(|l| l.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(id)))
        .cloned()
        .ok_or_else(|| format!("no account {id}"))?;
    let service = acc.get("service").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let name = acc.get("name").and_then(|x| x.as_str()).unwrap_or(id).to_string();
    let current_id = state.get("active").and_then(|m| m.get(&service)).and_then(|x| x.as_str()).map(str::to_string);
    if current_id.as_deref() == Some(id) {
        return Ok(format!("Already {name}"));
    }
    match service.as_str() {
        "claude" | "codex" => {
            let var = if service == "claude" { "CLAUDE_CONFIG_DIR" } else { "CODEX_HOME" };
            let is_default = acc.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false);
            let dir = acc.get("dir").and_then(|x| x.as_str()).unwrap_or("");
            let value = if is_default || dir.is_empty() { None } else { Some(dir) };
            set_user_env(var, value)?;
            set_active(&mut state, &service, id);
            write_state(&path, &state)?;
            if service != "claude" {
                return Ok(format!("{name}: new terminals use it"));
            }
            // Claude Code: VS Code's terminals follow too, and the ones still
            // running Claude Code on the old account close (asked first).
            set_vscode_terminal_env(var, value);
            Ok(match close_claude_terminals() {
                0 => format!("{name}: new terminals use it"),
                1 => format!("{name}: closed 1 terminal, new ones use it"),
                n => format!("{name}: closed {n} terminals, new ones use it"),
            })
        }
        "desktop" => {
            let current = current_id.as_deref().and_then(|cid| {
                state.get("accounts")?.as_array()?.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(cid)).cloned()
            });
            let carry = std::fs::read(root().join("settings.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|s| s.get("carryChat").and_then(|x| x.as_bool()))
                .unwrap_or(true);
            let target_dir = account_dir(&acc, id);
            let current_dir = current.as_ref().and_then(|c| c.get("id").and_then(|x| x.as_str()).map(|cid| account_dir(c, cid)));
            let last_exe = desktop::quit()?;
            // Claude lists its chats when it starts: every account's chats
            // in every account first, while it is closed.
            sync_desktop_chats(true);
            let sup = desktop::support();
            let from_uuid = desktop::account_uuid(&sup.join("config.json"));
            desktop::swap(current_dir.as_deref(), &target_dir, &sup, &root())?;
            set_active(&mut state, "desktop", id);
            write_state(&path, &state)?;
            let carried = if carry {
                desktop::carry_last_chat(from_uuid.as_deref(), desktop::account_uuid(&sup.join("config.json")).as_deref(), &sup, &root())
            } else {
                None
            };
            if !desktop::launch(last_exe.as_deref()) {
                return Ok(format!("Claude is {name}: open it from Start"));
            }
            Ok(match carried {
                Some(t) => format!("Claude is {name}, with \"{t}\""),
                None if desktop::slot_has_login(&target_dir) || desktop::has_login(&sup) => format!("Claude is {name}"),
                None => format!("Sign in to Claude as {name}"),
            })
        }
        "antigravity" => antigravity::switch(id, &name),
        _ => Err(format!("can't switch {service}")),
    }
}

/// An account's folder: "dir" as saved, else %USERPROFILE%\.accountdeck\<service>\<id>.
fn account_dir(acc: &Value, id: &str) -> PathBuf {
    match acc.get("dir").and_then(|x| x.as_str()) {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => root().join(acc.get("service").and_then(|x| x.as_str()).unwrap_or("desktop")).join(id),
    }
}

fn set_active(state: &mut Value, service: &str, id: &str) {
    if !state.get("active").is_some_and(|a| a.is_object()) {
        state["active"] = Value::Object(Default::default());
    }
    state["active"][service] = Value::String(id.to_string());
}

/// Written beside and renamed over, so a crash never leaves half a file.
fn write_state(path: &Path, state: &Value) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Sets (None: removes) a per-user environment variable in HKCU\Environment and
/// tells Windows, so Explorer and terminals opened after this see it.
fn set_user_env(name: &str, value: Option<&str>) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};
    let key = w!("Environment");
    let n = HSTRING::from(name);
    unsafe {
        match value {
            Some(v) => {
                let v = HSTRING::from(v);
                let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, (v.len() + 1) * 2);
                RegSetKeyValueW(HKEY_CURRENT_USER, key, &n, REG_SZ.0, Some(bytes.as_ptr() as *const _), bytes.len() as u32)
                    .ok()
                    .map_err(|e| e.to_string())?;
            }
            None => {
                let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, &n);
                if !(r.is_ok() || r.0 == 2) {
                    return Err(format!("{r:?}"));
                }
            }
        }
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            5000,
            None,
        );
    }
    Ok(())
}

mod desktop {
    use super::*;

    /// The files that hold Claude Desktop's login. Current versions keep the
    /// cookie database in Network\, older ones at the top level: both handled.
    pub const FILES: [&str; 5] = ["Cookies", "Cookies-journal", "Network\\Cookies", "Network\\Cookies-journal", "config.json"];
    const COOKIES: [&str; 2] = ["Cookies", "Network\\Cookies"];

    fn env_dir(var: &str) -> PathBuf {
        std::env::var_os(var).map(PathBuf::from).unwrap_or_default()
    }

    fn mtime(p: &Path) -> u64 {
        std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
    }

    fn dirs(p: &Path) -> Vec<(String, PathBuf)> {
        std::fs::read_dir(p)
            .map(|r| r.flatten().filter(|e| e.path().is_dir()).map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect())
            .unwrap_or_default()
    }

    /// Claude Desktop's data folder. Direct installer: %APPDATA%\Claude. Store /
    /// MSIX: %LOCALAPPDATA%\Claude-Data\claude_<publisher> (5.x) or the package's
    /// LocalCache. When several exist, the one used most recently wins.
    pub fn support() -> PathBuf {
        let local = env_dir("LOCALAPPDATA");
        let mut c: Vec<PathBuf> = Vec::new();
        for (name, p) in dirs(&local.join("Claude-Data")) {
            if name.to_ascii_lowercase().starts_with("claude") {
                c.push(p);
            }
        }
        for (name, p) in dirs(&local.join("Packages")) {
            let l = name.to_ascii_lowercase();
            if l.starts_with("claude_") || l.starts_with("anthropic.claude_") {
                for sub in ["LocalCache\\Roaming\\Claude", "LocalCache\\Local\\Claude"] {
                    if p.join(sub).is_dir() {
                        c.push(p.join(sub));
                    }
                }
            }
        }
        let direct = env_dir("APPDATA").join("Claude");
        if direct.is_dir() {
            c.push(direct.clone());
        }
        let score = |d: &PathBuf| mtime(&d.join("config.json")).max(mtime(&d.join("Network\\Cookies"))).max(mtime(&d.join("Cookies")));
        c.into_iter().max_by_key(score).unwrap_or(direct)
    }

    pub fn has_login(sup: &Path) -> bool {
        COOKIES.iter().any(|f| sup.join(f).exists())
    }

    pub fn slot_has_login(dir: &Path) -> bool {
        has_login(dir)
    }

    pub fn account_uuid(config: &Path) -> Option<String> {
        let v: Value = serde_json::from_slice(&std::fs::read(config).ok()?).ok()?;
        v.get("lastKnownAccountUuid")?.as_str().map(str::to_string)
    }

    fn copy(from: &Path, to: &Path) -> Result<(), String> {
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::copy(from, to).map(|_| ()).map_err(|e| format!("{}: {e}", to.display()))
    }

    fn rm(p: &Path) -> Result<(), String> {
        match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", p.display())),
            _ => Ok(()),
        }
    }

    /// Saves the login in Claude now into `current`'s folder and puts `target`'s
    /// in place (a new account: signed out, the app's own settings kept).
    pub fn swap(current: Option<&Path>, target: &Path, sup: &Path, base: &Path) -> Result<(), String> {
        // One-time safety copy of the login there was before any switch.
        let backup = base.join("desktop").join("_original-backup");
        if !backup.exists() {
            std::fs::create_dir_all(&backup).map_err(|e| e.to_string())?;
            for f in FILES {
                if sup.join(f).exists() {
                    copy(&sup.join(f), &backup.join(f))?;
                }
            }
        }
        if let Some(cur) = current {
            std::fs::create_dir_all(cur).map_err(|e| e.to_string())?;
            for f in FILES {
                rm(&cur.join(f))?;
                if sup.join(f).exists() {
                    copy(&sup.join(f), &cur.join(f))?;
                }
            }
        }
        if slot_has_login(target) {
            for f in FILES {
                rm(&sup.join(f))?;
                if target.join(f).exists() {
                    copy(&target.join(f), &sup.join(f))?;
                }
            }
        } else {
            for f in FILES.iter().filter(|f| **f != "config.json") {
                rm(&sup.join(f))?;
            }
            let cfg = sup.join("config.json");
            if let Some(mut v) = std::fs::read(&cfg).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                if let Some(o) = v.as_object_mut() {
                    o.retain(|k, _| !k.starts_with("oauth:") && k != "lastKnownAccountUuid");
                }
                std::fs::write(&cfg, serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    /// Moves the most recently opened Code-tab chat into the new account's list
    /// (claude-code-sessions\<account>\<org>\local_*.json), a copy kept in
    /// .accountdeck\moved-chats. Returns its title.
    pub fn carry_last_chat(from: Option<&str>, to: Option<&str>, sup: &Path, base: &Path) -> Option<String> {
        let (from, to) = (from?, to?);
        if from == to {
            return None;
        }
        let sessions = sup.join("claude-code-sessions");
        let mut last: Option<(PathBuf, Value, f64)> = None;
        for (_, org) in dirs(&sessions.join(from)) {
            for e in std::fs::read_dir(&org).ok()?.flatten() {
                let f = e.file_name().to_string_lossy().into_owned();
                if !(f.starts_with("local_") && f.ends_with(".json")) {
                    continue;
                }
                let Some(j) = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
                if j.get("isArchived").and_then(|x| x.as_bool()) == Some(true) {
                    continue;
                }
                let t = j.get("lastFocusedAt").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if last.as_ref().is_none_or(|l| t > l.2) {
                    last = Some((e.path(), j, t));
                }
            }
        }
        let (path, mut json, _) = last?;
        let to_dir = sessions.join(to);
        let newest = |org: &Path| {
            std::fs::read_dir(org)
                .map(|r| r.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("local_")).map(|e| mtime(&e.path())).max().unwrap_or(0))
                .unwrap_or(0)
        };
        let org = dirs(&to_dir).into_iter().map(|(_, p)| p).max_by_key(|p| newest(p))?;
        let name = path.file_name()?.to_owned();
        let dest = org.join(&name);
        if dest.exists() {
            return None;
        }
        let keep = base.join("moved-chats");
        let _ = std::fs::create_dir_all(&keep);
        let _ = std::fs::copy(&path, keep.join(&name));
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        json["lastFocusedAt"] = Value::from(now);
        std::fs::write(&dest, serde_json::to_string(&json).ok()?).ok()?;
        let _ = std::fs::remove_file(&path);
        Some(json.get("title").and_then(|x| x.as_str()).unwrap_or("your last chat").to_string())
    }

    /// Runs a PowerShell script without a window; its output, trimmed.
    fn ps(script: &str) -> Option<String> {
        use std::os::windows::process::CommandExt;
        let wide: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &base64(&wide)])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub(super) fn base64(b: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        s
    }

    // Claude Desktop is claude.exe, and so can Claude Code's CLI be: matched by install folder, never by name alone.
    const FILTER: &str = r"function Get-Desk { Get-Process -Name claude -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ($_.Path -like '*\AnthropicClaude\*' -or $_.Path -like '*\WindowsApps\Claude_*' -or $_.Path -like '*\WindowsApps\Anthropic*' -or $_.Path -like '*\Programs\Claude\*' -or $_.Path -like '*\Anthropic\Claude\*') } }";

    /// Closes Claude Desktop: politely first, then ends it. Returns the exe it
    /// ran from (to open the same one again), or an error when it won't close.
    pub fn quit() -> Result<Option<String>, String> {
        let script = format!(
            r"{FILTER}
$p = @(Get-Desk)
if ($p.Count -eq 0) {{ 'exe:'; 'gone'; exit }}
'exe:' + $p[0].Path
$p | ForEach-Object {{ try {{ [void]$_.CloseMainWindow() }} catch {{}} }}
for ($i = 0; $i -lt 8; $i++) {{ Start-Sleep -Milliseconds 500; if (@(Get-Desk).Count -eq 0) {{ Start-Sleep -Milliseconds 1000; 'gone'; exit }} }}
Get-Desk | Stop-Process -Force -ErrorAction SilentlyContinue
for ($i = 0; $i -lt 40; $i++) {{ Start-Sleep -Milliseconds 500; if (@(Get-Desk).Count -eq 0) {{ Start-Sleep -Milliseconds 1200; 'gone'; exit }} }}
'still'"
        );
        let out = ps(&script).ok_or("couldn't run PowerShell")?;
        let exe = out.lines().find_map(|l| l.strip_prefix("exe:")).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        if out.lines().any(|l| l.trim() == "gone") {
            Ok(exe)
        } else {
            Err("Claude didn't close: quit it from its tray icon".into())
        }
    }

    fn start_app(app_id: &str) -> bool {
        std::process::Command::new("explorer.exe").arg(format!("shell:AppsFolder\\{app_id}")).spawn().is_ok()
    }

    /// Opens Claude Desktop again: the Store app through its AppID, or the installed exe.
    pub fn launch(last_exe: Option<&str>) -> bool {
        let store = last_exe.is_none_or(|e| e.to_ascii_lowercase().contains("\\windowsapps\\"));
        if store {
            if let Some(id) = ps("(Get-StartApps | Where-Object { $_.AppID -like 'Claude_*!*' -or $_.AppID -like 'Anthropic*Claude*!*' } | Select-Object -First 1).AppID").filter(|s| !s.is_empty()) {
                return start_app(&id);
            }
        }
        let local = env_dir("LOCALAPPDATA");
        let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Program Files"));
        let mut list = vec![local.join("AnthropicClaude\\claude.exe"), local.join("Programs\\Claude\\Claude.exe"), pf.join("Claude\\Claude.exe")];
        if let Some(e) = last_exe {
            list.push(PathBuf::from(e));
        }
        if let Some(exe) = list.into_iter().find(|p| p.exists()) {
            return std::process::Command::new(&exe).current_dir(exe.parent().unwrap_or(Path::new("."))).spawn().is_ok();
        }
        match ps("(Get-StartApps | Where-Object { $_.Name -eq 'Claude' } | Select-Object -First 1).AppID").filter(|s| !s.is_empty()) {
            Some(id) => start_app(&id),
            None => false,
        }
    }
}

// ── Antigravity ─────────────────────────────────────────────────────────────
// As kanmuri-linux does it (5 Dec 2026). Antigravity keeps its one login in the
// OS credential store: on Linux the keyring entry service=gemini
// username=antigravity, here Credential Manager's generic `gemini:antigravity`
// (user "antigravity", persisted on this machine; read 7 Dec 2026). Either way
// a UTF-8 JSON blob with the OAuth token and `id_token_email`. An account is a
// copy of that blob, one per e-mail, its id `antigravity-<e-mail slug>` and its
// name the e-mail's local part. kanmuri-linux keeps the copies in
// .accountdeck/antigravity/<id>/keyring.secret; here they stay in Credential
// Manager (`Kanmuri:antigravity:<id>`), so no token lands on disk.
//  - Capture (each look at the accounts): the live login is copied into its
//    account (made on first sight) and marked active, so a token Antigravity
//    refreshed is never lost. Signed out: no account is active.
//  - Switch: capture, close the app (it reads its login only at start), capture
//    again (it may have refreshed the token while closing), write the chosen
//    copy back, open the app again.
//  - Add: close the app, capture, delete the live entry (on this PC only: the
//    token is not revoked) and open the app signed out, to sign in with another
//    account; the next capture adds it.
// No usage: kanmuri-linux reads it from `agy usage`, and Windows has no `agy`.
pub mod antigravity {
    use super::*;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Security::Credentials::{CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC};

    /// The login Antigravity reads.
    const LIVE: &str = "gemini:antigravity";
    const LIVE_USER: &str = "antigravity";
    /// Credential Manager's limit for a generic credential's blob.
    const BLOB_MAX: usize = 5 * 512;

    fn copy_target(id: &str) -> String {
        format!("Kanmuri:antigravity:{id}")
    }

    fn cred_read(target: &str) -> Option<String> {
        unsafe {
            let mut p: *mut CREDENTIALW = std::ptr::null_mut();
            CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut p).ok()?;
            let c = &*p;
            let bytes = if c.CredentialBlob.is_null() { Vec::new() } else { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec() };
            CredFree(p as *const _);
            String::from_utf8(bytes).ok().filter(|s| !s.trim().is_empty())
        }
    }

    fn cred_write(target: &str, user: &str, blob: &str) -> Result<(), String> {
        if blob.len() > BLOB_MAX {
            return Err("the login is too big for Credential Manager".into());
        }
        let mut t: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        let mut u: Vec<u16> = user.encode_utf16().chain(Some(0)).collect();
        let mut b = blob.as_bytes().to_vec();
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(t.as_mut_ptr()),
            UserName: PWSTR(u.as_mut_ptr()),
            CredentialBlobSize: b.len() as u32,
            CredentialBlob: b.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        unsafe { CredWriteW(&c, 0) }.map_err(|e| format!("Credential Manager: {e}"))
    }

    fn cred_delete(target: &str) -> Result<(), String> {
        match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == windows::Win32::Foundation::ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(e) => Err(format!("Credential Manager: {e}")),
        }
    }

    /// The e-mail the login is for (`id_token_email`); nothing else is read.
    pub fn email(blob: &str) -> Option<String> {
        let v: Value = serde_json::from_str(blob).ok()?;
        Some(v.get("id_token_email")?.as_str()?.trim().to_string()).filter(|e| !e.is_empty())
    }

    /// kanmuri-linux's id: `antigravity-` and the e-mail in lower case, every
    /// other character than a letter or digit a dash.
    pub fn id_for(email: &str) -> String {
        let slug: String = email.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        format!("antigravity-{}", slug.trim_matches('-'))
    }

    /// Whether the account has a saved login to switch to.
    pub fn has_saved(id: &str) -> bool {
        !demo() && cred_read(&copy_target(id)).is_some()
    }

    /// The live login's account in `state` (added on first sight) made the
    /// active one; signed out (`live_email` None), no account is. Its id.
    pub fn capture_into(state: &mut Value, live_email: Option<&str>) -> Option<String> {
        if !state.get("accounts").is_some_and(|l| l.is_array()) {
            state["accounts"] = Value::Array(Vec::new());
        }
        let Some(email) = live_email else {
            if state.get("active").and_then(|a| a.get("antigravity")).is_some() {
                set_active(state, "antigravity", "");
            }
            return None;
        };
        let found = state["accounts"].as_array().and_then(|l| {
            l.iter()
                .find(|a| a.get("service").and_then(|x| x.as_str()) == Some("antigravity") && a.get("email").and_then(|x| x.as_str()) == Some(email))
                .and_then(|a| a.get("id").and_then(|x| x.as_str()).map(str::to_string))
        });
        let id = found.unwrap_or_else(|| {
            let id = id_for(email);
            let name = email.split('@').next().unwrap_or(email).to_string();
            if let Some(l) = state["accounts"].as_array_mut() {
                l.push(serde_json::json!({ "id": id, "service": "antigravity", "name": name, "email": email }));
            }
            id
        });
        set_active(state, "antigravity", &id);
        Some(id)
    }

    /// Copies the live login into its account and saves the state when it
    /// changed. Nothing is written for an account whose copy couldn't be saved.
    fn capture_now() {
        // Demo accounts and snapshots never write the real ones.
        if demo() || std::env::var_os("KANMURI_SNAPSHOT").is_some() {
            return;
        }
        let live = cred_read(LIVE);
        let path = state_path();
        let Some(before) = read_json(&path) else { return }; // no accounts set up: nothing to add to
        let mut state = before.clone();
        if let Some(id) = capture_into(&mut state, live.as_deref().and_then(email).as_deref()) {
            let blob = live.as_deref().unwrap_or("");
            if cred_read(&copy_target(&id)).as_deref() != Some(blob) {
                if let Err(e) = cred_write(&copy_target(&id), &id, blob) {
                    crate::store::log(&format!("accounts: antigravity: saving {id} failed: {e}"));
                    return;
                }
            }
        }
        if state != before {
            let _ = write_state(&path, &state);
        }
    }

    /// `capture_now`, at most every 2 s (the Accounts tab asks on each refresh).
    pub fn capture() {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        {
            let Ok(mut last) = LAST.lock() else { return };
            if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                return;
            }
            *last = Some(Instant::now());
        }
        capture_now();
    }

    /// Antigravity's main processes from (pid, parent pid, exe name): an
    /// Antigravity.exe not started by another (its helpers are).
    pub fn main_pids(procs: &[(u32, u32, String)]) -> Vec<u32> {
        let is_ag = |name: &str| name.eq_ignore_ascii_case("antigravity.exe");
        procs
            .iter()
            .filter(|(_, _, n)| is_ag(n))
            .filter(|(_, ppid, _)| !procs.iter().any(|(pid, _, n)| pid == ppid && is_ag(n)))
            .map(|(pid, _, _)| *pid)
            .collect()
    }

    fn processes() -> Vec<(u32, u32, String)> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
        let mut procs = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                procs.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        procs
    }

    pub fn running() -> bool {
        !app_pids().is_empty()
    }

    /// The app's main processes, without the agy CLI's sidecars: those are
    /// Antigravity.exe run as Node (`agy-node.cmd --import=… server.cjs`),
    /// started by cmd.exe, windowless, and left behind when their CLI dies.
    /// Counted as the app they kept "Add another…" waiting 15 s for a close
    /// that never comes (7 Dec 2026, six orphans from 16:42).
    fn app_pids() -> Vec<u32> {
        main_pids(&processes()).into_iter().filter(|p| !command_line(*p).is_some_and(|c| is_node_run(&c))).collect()
    }

    /// Electron run as Node gets a script or Node's own flags; the app itself
    /// gets neither.
    pub fn is_node_run(cmd: &str) -> bool {
        cmd.split_whitespace().skip(1).any(|a| {
            let a = a.trim_matches('"').to_ascii_lowercase();
            a.starts_with("--import=") || a.starts_with("--require") || [".js", ".cjs", ".mjs"].iter().any(|x| a.ends_with(x))
        })
    }

    /// Another process's command line (ProcessCommandLineInformation, 8.1+).
    fn command_line(pid: u32) -> Option<String> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtQueryInformationProcess(h: HANDLE, class: u32, info: *mut u8, len: u32, ret: *mut u32) -> i32;
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut ret = 0u32;
            let st = NtQueryInformationProcess(h, 60, buf.as_mut_ptr(), buf.len() as u32, &mut ret);
            let _ = CloseHandle(h);
            if st < 0 {
                return None;
            }
            // UNICODE_STRING { u16 Length, u16 Max, pad, *u16 Buffer }, the text after it.
            let len = u16::from_ne_bytes([buf[0], buf[1]]) as usize / 2;
            let ptr = usize::from_ne_bytes(buf[8..16].try_into().ok()?);
            let off = ptr.checked_sub(buf.as_ptr() as usize)?;
            if off + len * 2 > buf.len() {
                return None;
            }
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr as *const u16, len)))
        }
    }

    fn exe_path(pid: u32) -> Option<PathBuf> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        }
    }

    /// Where the installer puts it.
    fn default_exe() -> PathBuf {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("Programs\\antigravity\\Antigravity.exe")
    }

    /// Asks each of the main processes' windows to close, as their close button.
    fn post_close(pids: &[u32]) {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE};
        unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
            let pids = &*(lp.0 as *const Vec<u32>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() && GetWindow(hwnd, GW_OWNER).map_or(true, |o| o.is_invalid()) {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            BOOL(1)
        }
        let list: Vec<u32> = pids.to_vec();
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&list as *const Vec<u32> as isize));
        }
    }

    /// Closes the app as closing its windows would (kanmuri-linux: SIGTERM to
    /// the main process) and waits up to 15 s; never forced, so unsaved work
    /// can ask first. The exe to open again; None when it wasn't running.
    fn close() -> Result<Option<PathBuf>, String> {
        let mains = app_pids();
        if mains.is_empty() {
            return Ok(None);
        }
        let exe = mains.iter().find_map(|p| exe_path(*p)).unwrap_or_else(default_exe);
        post_close(&mains);
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(250));
            if !running() {
                return Ok(Some(exe));
            }
        }
        Err("Antigravity didn't close: close it, then try again".into())
    }

    fn open(exe: &Path) -> bool {
        exe.exists()
            && std::process::Command::new(exe)
                .current_dir(exe.parent().unwrap_or(Path::new(".")))
                .env_remove("ELECTRON_RUN_AS_NODE")
                .spawn()
                .is_ok()
    }

    /// Switches Antigravity to the account. Blocking: off the UI thread.
    pub fn switch(id: &str, name: &str) -> Result<String, String> {
        capture_now(); // the current login's latest token first
        if cred_read(&copy_target(id)).is_none() {
            return Err(format!("{name} has no saved login: add it again"));
        }
        let exe = close()?;
        capture_now(); // it may have refreshed the token while closing
        let blob = cred_read(&copy_target(id)).ok_or_else(|| format!("{name} has no saved login: add it again"))?;
        cred_write(LIVE, LIVE_USER, &blob)?;
        edit_state(|_, active| {
            active.insert("antigravity".into(), Value::String(id.to_string()));
            Ok(())
        })?;
        Ok(match exe {
            Some(e) if open(&e) => format!("Antigravity is {name}"),
            Some(_) => format!("Antigravity is {name}: open it from Start"),
            None => format!("Antigravity is {name} next time it opens"),
        })
    }

    /// Signs Antigravity out on this PC (the live entry deleted, the token not
    /// revoked, the current login kept as its account) and opens it to sign
    /// in with another account. Blocking: off the UI thread.
    pub fn add() -> Result<String, String> {
        if demo() {
            return Err("demo accounts".into());
        }
        if !state_path().exists() {
            return Err("no accounts set up".into());
        }
        let exe = close()?;
        capture_now();
        cred_delete(LIVE)?;
        edit_state(|_, active| {
            active.insert("antigravity".into(), Value::String(String::new()));
            Ok(())
        })?;
        let exe = exe.unwrap_or_else(default_exe);
        Ok(if open(&exe) {
            "Antigravity opened signed out: sign in there with the other account, and it shows up here.".into()
        } else {
            "Antigravity is signed out: open it and sign in with the other account, and it shows up here.".into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_email_and_id_as_kanmuri_linux() {
        assert_eq!(antigravity::email(r#"{"token":{"access_token":"x"},"id_token_email":" a@b.c ","writer_id":"w"}"#).as_deref(), Some("a@b.c"));
        assert_eq!(antigravity::email(r#"{"id_token_email":""}"#), None);
        assert_eq!(antigravity::email("nope"), None);
        assert_eq!(antigravity::id_for("Ichirou.Buki@gmail.com"), "antigravity-ichirou-buki-gmail-com");
    }

    #[test]
    fn antigravity_capture_adds_once_and_follows_sign_out() {
        let mut s: Value = serde_json::from_str(r#"{"accounts":[{"id":"codex-main","service":"codex","name":"Main"}],"active":{"codex":"codex-main"}}"#).unwrap();
        let id = antigravity::capture_into(&mut s, Some("ichirou.buki@gmail.com")).unwrap();
        assert_eq!(id, "antigravity-ichirou-buki-gmail-com");
        assert_eq!(s["active"]["antigravity"], id.as_str());
        let a = parse(s.to_string().as_bytes());
        let ag = a.iter().find(|a| a.service == "antigravity").unwrap();
        assert_eq!((ag.name.as_str(), ag.active), ("ichirou.buki", true));
        // Seen again (a renamed account keeps its name): not added twice.
        s["accounts"][1]["name"] = Value::String("Work".into());
        assert_eq!(antigravity::capture_into(&mut s, Some("ichirou.buki@gmail.com")).as_deref(), Some(id.as_str()));
        assert_eq!(s["accounts"].as_array().unwrap().len(), 2);
        assert_eq!(s["accounts"][1]["name"], "Work");
        // A second account signs in: added and active.
        let id2 = antigravity::capture_into(&mut s, Some("mihawk@gmail.com")).unwrap();
        assert_eq!(s["accounts"].as_array().unwrap().len(), 3);
        assert_eq!(s["active"]["antigravity"], id2.as_str());
        // Signed out: none active, both kept, Codex untouched.
        assert_eq!(antigravity::capture_into(&mut s, None), None);
        assert_eq!(s["active"]["antigravity"], "");
        assert_eq!(s["active"]["codex"], "codex-main");
        assert!(parse(s.to_string().as_bytes()).iter().filter(|a| a.service == "antigravity").all(|a| !a.active));
    }

    #[test]
    fn antigravity_signed_out_with_no_account_changes_nothing() {
        let mut s: Value = serde_json::from_str(r#"{"accounts":[],"active":{"codex":"codex-main"}}"#).unwrap();
        let before = s.clone();
        assert_eq!(antigravity::capture_into(&mut s, None), None);
        assert_eq!(s, before);
    }

    #[test]
    fn antigravity_main_process_is_the_one_not_started_by_itself() {
        let p = |pid: u32, ppid: u32, name: &str| (pid, ppid, name.to_string());
        let procs = vec![
            p(1, 0, "explorer.exe"),
            p(10, 1, "Antigravity.exe"),
            p(11, 10, "Antigravity.exe"),
            p(12, 10, "Antigravity.exe"),
            p(13, 10, "language_server.exe"),
            p(20, 1, "Claude.exe"),
        ];
        assert_eq!(antigravity::main_pids(&procs), vec![10]);
        assert!(antigravity::main_pids(&procs[4..]).is_empty());
    }

    #[test]
    fn antigravity_agy_sidecar_is_not_the_app() {
        let side = r#""C:\Users\x\AppData\Local\Programs\antigravity\Antigravity.exe"  --import=file:///C:/Users/x/.gemini/antigravity/lib/node_modules/sidecar_sdk/register_loader.js dist/server.cjs"#;
        assert!(antigravity::is_node_run(side));
        assert!(!antigravity::is_node_run(r#""C:\Users\x\AppData\Local\Programs\antigravity\Antigravity.exe""#));
        assert!(!antigravity::is_node_run(r#""C:\a\Antigravity.exe" --disable-gpu C:\Codingers"#));
    }

    #[test]
    fn antigravity_is_not_added_by_name() {
        assert!(add("antigravity", "Someone").is_err());
    }

    #[test]
    fn reads_accounts_and_the_active_one() {
        let s = br#"{"accounts":[
            {"id":"desktop-default","service":"desktop","name":"Daffa Max","isDefault":true},
            {"id":"claude-default","service":"claude","name":"Partner"},
            {"id":"claude-daffa","service":"claude","name":"Daffa"},
            {"id":"chatgpt-x","service":"chatgpt","name":"Web"}],
            "active":{"desktop":"desktop-default","claude":"claude-daffa"}}"#;
        let a = parse(s);
        assert_eq!(a.len(), 3, "chatgpt is left out");
        assert!(a[0].active);
        assert!(!a[1].active);
        assert!(a[2].active);
        assert_eq!(a[2].name, "Daffa");
    }

    #[test]
    fn garbage_gives_nothing() {
        assert!(parse(b"").is_empty());
        assert!(parse(b"{}").is_empty());
        assert!(parse(b"[1,2]").is_empty());
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(desktop_b64(b""), "");
        assert_eq!(desktop_b64(b"f"), "Zg==");
        assert_eq!(desktop_b64(b"fo"), "Zm8=");
        assert_eq!(desktop_b64(b"foo"), "Zm9v");
        assert_eq!(desktop_b64(b"foobar"), "Zm9vYmFy");
    }

    fn desktop_b64(b: &[u8]) -> String {
        desktop::base64(b)
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kanmuri-accounts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn desktop_swap_saves_the_current_login_and_restores_the_target() {
        let base = scratch("swap");
        let sup = base.join("sup");
        let cur = base.join("desktop").join("a");
        let tgt = base.join("desktop").join("b");
        std::fs::create_dir_all(sup.join("Network")).unwrap();
        std::fs::write(sup.join("Network\\Cookies"), "A-cookies").unwrap();
        std::fs::write(sup.join("config.json"), r#"{"lastKnownAccountUuid":"ua","theme":"dark"}"#).unwrap();
        std::fs::create_dir_all(tgt.join("Network")).unwrap();
        std::fs::write(tgt.join("Network\\Cookies"), "B-cookies").unwrap();
        std::fs::write(tgt.join("config.json"), r#"{"lastKnownAccountUuid":"ub"}"#).unwrap();

        desktop::swap(Some(&cur), &tgt, &sup, &base).unwrap();

        assert_eq!(std::fs::read_to_string(cur.join("Network\\Cookies")).unwrap(), "A-cookies");
        assert_eq!(std::fs::read_to_string(sup.join("Network\\Cookies")).unwrap(), "B-cookies");
        assert_eq!(desktop::account_uuid(&sup.join("config.json")).as_deref(), Some("ub"));
        assert!(base.join("desktop\\_original-backup\\Network\\Cookies").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn desktop_swap_to_a_new_account_signs_out_and_keeps_settings() {
        let base = scratch("new");
        let sup = base.join("sup");
        let tgt = base.join("desktop").join("fresh");
        std::fs::create_dir_all(&sup).unwrap();
        std::fs::write(sup.join("Cookies"), "x").unwrap();
        std::fs::write(sup.join("config.json"), r#"{"oauth:tokenCacheV2":"t","lastKnownAccountUuid":"u","theme":"dark"}"#).unwrap();

        desktop::swap(None, &tgt, &sup, &base).unwrap();

        assert!(!sup.join("Cookies").exists());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(sup.join("config.json")).unwrap()).unwrap();
        assert!(v.get("oauth:tokenCacheV2").is_none());
        assert!(v.get("lastKnownAccountUuid").is_none());
        assert_eq!(v["theme"], "dark");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_last_chat_moves_to_the_new_account() {
        let base = scratch("chat");
        let sup = base.join("sup");
        let from = sup.join("claude-code-sessions\\ua\\org1");
        let to = sup.join("claude-code-sessions\\ub\\org2");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("local_old.json"), r#"{"title":"old","lastFocusedAt":1}"#).unwrap();
        std::fs::write(from.join("local_new.json"), r#"{"title":"new one","lastFocusedAt":5}"#).unwrap();
        std::fs::write(from.join("local_arch.json"), r#"{"title":"arch","lastFocusedAt":9,"isArchived":true}"#).unwrap();

        let t = desktop::carry_last_chat(Some("ua"), Some("ub"), &sup, &base);

        assert_eq!(t.as_deref(), Some("new one"));
        assert!(to.join("local_new.json").exists());
        assert!(!from.join("local_new.json").exists());
        assert!(base.join("moved-chats\\local_new.json").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Live, on this PC's real accounts: Claude Code to its first other
    /// account and back to Main, checking the user variable and state.json.
    /// Run outside any app container: `cargo test -p kanmuri live_claude -- --ignored`.
    #[test]
    #[ignore]
    fn live_claude_code_round_trip() {
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
        let read_var = || -> Option<String> {
            let mut buf = vec![0u16; 1024];
            let mut len = (buf.len() * 2) as u32;
            let r = unsafe {
                RegGetValueW(HKEY_CURRENT_USER, windows::core::w!("Environment"), windows::core::w!("CLAUDE_CONFIG_DIR"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
            };
            r.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
        };
        let list = load();
        let main = list.iter().find(|a| a.service == "claude" && a.id == "claude-default").expect("Main account").clone();
        let other = list.iter().find(|a| a.service == "claude" && a.id != main.id).expect("a second Claude Code account").clone();
        assert!(main.active, "start from Main");
        println!("before: {:?}", read_var());
        println!("{}", switch(&other.id).unwrap());
        assert_eq!(read_var().as_deref(), Some(other.dir.as_str()));
        assert!(load().iter().any(|a| a.id == other.id && a.active));
        println!("{}", switch(&main.id).unwrap());
        assert_eq!(read_var(), None, "Main removes the variable");
        assert!(load().iter().any(|a| a.id == main.id && a.active));
        println!("round trip ok");
    }

    /// Add, rename, remove and the same-account warning, in a made-up home
    /// (USERPROFILE pointed at a scratch folder; run alone:
    /// cargo test -p kanmuri manage_in_a_scratch_home -- --ignored --test-threads=1).
    #[test]
    #[ignore]
    fn manage_in_a_scratch_home() {
        let home = scratch("home");
        let old = std::env::var_os("USERPROFILE");
        std::env::set_var("USERPROFILE", &home);
        let main_dir = home.join(".claude");
        std::fs::create_dir_all(&main_dir).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"accountUuid":"u1","emailAddress":"a@x.com"}}"#).unwrap();
        std::fs::create_dir_all(home.join(".accountdeck")).unwrap();
        let state = serde_json::json!({ "accounts": [
            { "id": "claude-default", "service": "claude", "name": "Main", "isDefault": true, "dir": main_dir.to_string_lossy() } ],
            "active": { "claude": "claude-default" } });
        std::fs::write(home.join(".accountdeck\\state.json"), state.to_string()).unwrap();

        let id = add("claude", "Second One").unwrap();
        assert_eq!(id, "claude-second-one");
        let dir = home.join(".accountdeck\\claude\\claude-second-one");
        assert!(dir.is_dir());
        // Signed in to the same account as Main: warned.
        std::fs::write(dir.join(".claude.json"), r#"{"oauthAccount":{"accountUuid":"u1","emailAddress":"a@x.com"}}"#).unwrap();
        let m = managed();
        let second = m.iter().find(|x| x.id == id).unwrap();
        assert_eq!(second.signed_in_as, "a@x.com");
        assert_eq!(second.warning, "Same account as Main");
        rename(&id, "Renamed").unwrap();
        assert!(load().iter().any(|a| a.id == id && a.name == "Renamed"));
        assert!(remove("claude-default").is_err(), "Main stays");
        remove(&id).unwrap();
        assert!(!load().iter().any(|a| a.id == id));
        assert!(!dir.exists(), "moved aside");
        assert_eq!(std::fs::read_dir(home.join(".accountdeck\\_removed")).unwrap().count(), 1, "kept in _removed");

        match old {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn base64url_reads_jwt_payloads() {
        assert_eq!(base64url("eyJlbWFpbCI6ImFAeC5jb20ifQ").unwrap(), br#"{"email":"a@x.com"}"#);
    }

    #[test]
    fn only_shells_running_claude_code_close() {
        let p = |pid: u32, ppid: u32, name: &str| (pid, ppid, name.to_string());
        let procs = vec![
            p(1, 0, "explorer.exe"),
            // Claude Desktop and the Claude Code inside it.
            p(10, 1, "Claude.exe"),
            p(11, 10, "claude.exe"),
            // A VS Code terminal and a Windows Terminal tab running Claude Code.
            p(20, 2, "powershell.exe"),
            p(21, 20, "claude.exe"),
            p(30, 3, "pwsh.exe"),
            p(31, 30, "claude.exe"),
            p(32, 30, "claude.exe"),
            // A shell with no Claude Code in it.
            p(40, 2, "cmd.exe"),
            p(41, 40, "node.exe"),
        ];
        assert_eq!(terminal_shells(&procs), vec![20, 30]);
    }

    /// Live, by hand (closes nothing): `APPDATA=<scratch copy> cargo test -- --ignored live_claude_terminals --nocapture`.
    #[test]
    #[ignore]
    fn live_claude_terminals() {
        println!("shells running Claude Code: {:?}", claude_terminals());
        println!("VS Code settings changed: {}", set_vscode_terminal_env("CLAUDE_CONFIG_DIR", Some(r"C:\X\team")));
        println!("again (no change): {}", set_vscode_terminal_env("CLAUDE_CONFIG_DIR", Some(r"C:\X\team")));
        println!("default (null): {}", set_vscode_terminal_env("CLAUDE_CONFIG_DIR", None));
    }

    #[test]
    fn running_sessions_light_their_account() {
        let default = home().join(".claude").to_string_lossy().into_owned();
        let list = vec![
            Account { id: "claude-default".into(), service: "claude".into(), name: "Partner".into(), active: false, dir: default.clone() },
            Account { id: "claude-team".into(), service: "claude".into(), name: "Startup".into(), active: true, dir: r"C:\X\.accountdeck\claude\team".into() },
        ];
        // A terminal from before the switch: no CLAUDE_CONFIG_DIR, the default.
        let lit = with_claude_in_use(list.clone(), &[norm_dir("")]);
        assert!(lit[0].active && !lit[1].active);
        let lit = with_claude_in_use(list.clone(), &[norm_dir(r"c:\x\.accountdeck\claude\team\")]);
        assert!(!lit[0].active && lit[1].active);
        assert_eq!(with_claude_in_use(list.clone(), &[]), list, "no session heard: the switch stands");
        assert_eq!(norm_dir(&format!("{default}\\")), "");
    }

    #[test]
    fn active_is_set_even_when_missing() {
        let mut v: Value = serde_json::from_str(r#"{"accounts":[]}"#).unwrap();
        set_active(&mut v, "claude", "claude-x");
        assert_eq!(v["active"]["claude"], "claude-x");
    }
}

/// Where an account keeps its chats: a Claude Code account's `projects`
/// folder, or the Claude Desktop account's uuid (its Code-tab chats sit in
/// Claude Desktop's `claude-code-sessions\<uuid>`).
pub enum ChatHome {
    Code(PathBuf),
    Desktop { sessions: PathBuf, uuid: String },
}

/// Claude Desktop's chats synced between all its accounts here
/// (`chats::sync_desktop`). `closed`: Claude Desktop isn't running (a switch
/// has just quit it), so the account it was running as may be written too.
/// Blocking (hundreds of small files): off the UI thread.
pub fn sync_desktop_chats(closed: bool) -> crate::chats::SyncReport {
    // One at a time (start, the Accounts tab and a switch can overlap).
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if demo() {
        return Default::default();
    }
    let Some(state) = read_json(&state_path()) else { return Default::default() };
    let ids: Vec<String> = state
        .get("accounts")
        .and_then(|l| l.as_array())
        .map(|l| l.iter().filter(|a| a.get("service").and_then(|x| x.as_str()) == Some("desktop")).filter_map(|a| a.get("id")?.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let mut uuids: Vec<String> = Vec::new();
    let mut sessions = None;
    for id in &ids {
        if let Some(ChatHome::Desktop { sessions: s, uuid }) = chat_home(id) {
            if !uuids.contains(&uuid) {
                uuids.push(uuid);
            }
            sessions = Some(s);
        }
    }
    let Some(sessions) = sessions else { return Default::default() };
    let keep = if closed { None } else { desktop::account_uuid(&desktop::support().join("config.json")) };
    let r = crate::chats::sync_desktop(&sessions, &uuids, keep.as_deref(), &crate::store::data_dir().join("chat-sync.json"));
    if r.added + r.updated > 0 {
        crate::store::log(&format!("chats: Claude Desktop synced ({} added, {} updated)", r.added, r.updated));
    }
    r
}

pub fn chat_home(id: &str) -> Option<ChatHome> {
    let state = read_json(&state_path())?;
    let active = state.get("active").cloned().unwrap_or(Value::Null);
    let a = state.get("accounts")?.as_array()?.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(id))?.clone();
    let service = a.get("service").and_then(|x| x.as_str())?;
    let dir = account_dir(&a, id);
    match service {
        "claude" => Some(ChatHome::Code(dir.join("projects"))),
        "desktop" => {
            let is_active = active.get("desktop").and_then(|x| x.as_str()) == Some(id);
            let cfg = if is_active { desktop::support().join("config.json") } else { dir.join("config.json") };
            let uuid = desktop::account_uuid(&cfg)?;
            Some(ChatHome::Desktop { sessions: desktop::support().join("claude-code-sessions"), uuid })
        }
        _ => None,
    }
}

/// (service, config dir, is default) of an account.
fn slot_of(id: &str) -> Result<(String, PathBuf, bool, String), String> {
    let state = read_json(&state_path()).ok_or("no accounts set up")?;
    let a = state.get("accounts").and_then(|l| l.as_array()).and_then(|l| l.iter().find(|a| a.get("id").and_then(|x| x.as_str()) == Some(id))).cloned().ok_or("no such account")?;
    let service = a.get("service").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let is_default = a.get("isDefault").and_then(|x| x.as_bool()).unwrap_or(false);
    let name = a.get("name").and_then(|x| x.as_str()).unwrap_or(id).replace(['"', '&', '|', '<', '>', '^', '%'], " ");
    let dir = if is_default {
        match service.as_str() {
            "claude" => home().join(".claude"),
            "codex" => home().join(".codex"),
            _ => account_dir(&a, id),
        }
    } else {
        account_dir(&a, id)
    };
    Ok((service, dir, is_default, name))
}

/// A terminal for the account (its config folder set), in `cwd`, running
/// `run` when given (e.g. `claude --resume <id>`), as NotchDeck's.
pub fn terminal(id: &str, cwd: Option<&Path>, run: Option<&str>) -> Result<(), String> {
    let (service, dir, is_default, name) = slot_of(id)?;
    let var = match service.as_str() {
        "claude" => "CLAUDE_CONFIG_DIR",
        "codex" => "CODEX_HOME",
        "antigravity" => return Err("Antigravity has no terminal here".into()),
        _ => return Err("Claude Desktop has no terminal".into()),
    };
    let mut line = format!("title {name}");
    if let Some(r) = run {
        line.push_str(&format!(" & {r}"));
    }
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/k", &line]);
    if is_default {
        cmd.env_remove(var);
    } else {
        cmd.env(var, &dir);
    }
    let cwd = cwd.filter(|p| p.is_dir()).map(Path::to_path_buf).unwrap_or_else(home);
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0000_0010).current_dir(cwd).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Opens the account's folder in Explorer.
pub fn reveal(id: &str) -> Result<(), String> {
    let (_, dir, _, _) = slot_of(id)?;
    std::process::Command::new("explorer.exe").arg(&dir).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Claude Desktop's Code-tab chat folder (titles of Code chats it ran).
pub fn chat_sessions_dir() -> Option<PathBuf> {
    Some(desktop::support().join("claude-code-sessions"))
}

/// Claude Desktop's MCP config (shared by every account on this PC).
pub fn desktop_config() -> PathBuf {
    desktop::support().join("claude_desktop_config.json")
}

