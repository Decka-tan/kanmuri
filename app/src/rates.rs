// Exchange rates for the Calculator: the ECB's daily rates from Frankfurter
// (free, no account, no key), asked only when a sum names a currency, at most
// every REFRESH_S, and kept in %APPDATA%\Kanmuri\rates.json so they work offline.

use std::collections::HashMap;
use std::sync::Mutex;

use island_core::calc::Rates;
use serde_json::Value;

const URL: &str = "https://api.frankfurter.dev/v1/latest";
/// Rates older than this are asked for again (the ECB publishes once a working day).
const REFRESH_S: i64 = 6 * 3600;

struct Store {
    rates: Option<Rates>,
    fetched: i64,
    loaded: bool,
    running: bool,
}

static STORE: Mutex<Store> = Mutex::new(Store { rates: None, fetched: 0, loaded: false, running: false });

fn path() -> std::path::PathBuf {
    crate::store::data_dir().join("rates.json")
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Frankfurter's answer (or the cache, the same shape plus "fetched") → rates.
pub fn parse(body: &str) -> Option<(Rates, i64)> {
    let v: Value = serde_json::from_str(body.trim_start_matches('\u{feff}')).ok()?;
    let per_eur: HashMap<String, f64> = v.get("rates")?.as_object()?.iter().filter_map(|(k, x)| Some((k.clone(), x.as_f64()?))).collect();
    if per_eur.is_empty() {
        return None;
    }
    let date = v.get("date").and_then(Value::as_str).unwrap_or("").to_string();
    Some((Rates { per_eur, date }, v.get("fetched").and_then(Value::as_i64).unwrap_or(0)))
}

/// The rates in hand (the cache read the first time), if any.
pub fn current() -> Option<Rates> {
    let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if !s.loaded {
        s.loaded = true;
        if let Some((r, at)) = std::fs::read_to_string(path()).ok().as_deref().and_then(parse) {
            s.rates = Some(r);
            s.fetched = at;
        }
    }
    s.rates.clone()
}

/// Asks for fresh rates on a thread when they are missing or old; `done`
/// runs after a successful answer. Nothing while one is on its way.
pub fn refresh_in_background(done: impl FnOnce() + Send + 'static) {
    let _ = current();
    {
        let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
        if s.running || (s.rates.is_some() && now_s() - s.fetched < REFRESH_S) {
            return;
        }
        s.running = true;
    }
    std::thread::spawn(move || {
        let got = fetch();
        let ok = got.is_ok();
        {
            let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
            s.running = false;
            match got {
                Ok((r, body)) => {
                    s.rates = Some(r);
                    s.fetched = now_s();
                    if let Ok(mut v) = serde_json::from_str::<Value>(&body) {
                        v["fetched"] = Value::from(s.fetched);
                        let _ = std::fs::write(path(), v.to_string());
                    }
                }
                Err(e) => {
                    // Not asked again for a while: a failing network isn't hammered.
                    s.fetched = now_s() - REFRESH_S + 300;
                    crate::store::log(&format!("rates: {e}"));
                }
            }
        }
        if ok {
            done();
        }
    });
}

fn fetch() -> Result<(Rates, String), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(15))).user_agent("kanmuri").build().into();
    let mut r = agent.get(URL).call().map_err(|e| e.to_string())?;
    let body = r.body_mut().with_config().limit(64 * 1024).read_to_string().map_err(|e| e.to_string())?;
    let (rates, _) = parse(&body).ok_or("unexpected answer")?;
    Ok((rates, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_frankfurter() {
        let (r, at) = parse(r#"{"amount":1.0,"base":"EUR","date":"2026-11-20","rates":{"IDR":20071.37,"JPY":174.35}}"#).unwrap();
        assert_eq!(r.date, "2026-11-20");
        assert_eq!(r.per_eur["JPY"], 174.35);
        assert_eq!(at, 0);
        assert!(parse(r#"{"rates":{}}"#).is_none());
        assert!(parse("\u{feff}{\"date\":\"2026-11-20\",\"rates\":{\"JPY\":1.0}}").is_some(), "a BOM is skipped");
    }

    /// Live, by hand: `cargo test -- --ignored live_rates --nocapture`.
    #[test]
    #[ignore]
    fn live_rates() {
        let (r, _) = fetch().unwrap();
        println!("{} IDR {} JPY {} CNY {}", r.date, r.per_eur["IDR"], r.per_eur["JPY"], r.per_eur["CNY"]);
        println!("{:?}", island_core::calc::answer("15.000 jpy", Some(&r)));
    }
}
