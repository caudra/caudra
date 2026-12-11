//! What `metrics` reads of a tab's page: Chromium's counters for it, and the timings and web
//! vitals the page's own performance timeline holds, read in a world of their own so the page's
//! scripts cannot change them.

use serde_json::{Map, Value, json};

use crate::BrowserError;
use crate::agent::{DIALOG_OPEN, page_exception};
use crate::capture::CaptureSession;
use crate::network::COVERAGE;
use crate::tabs::Browser;

const WORLD: &str = "caudra-metrics";
const TENTHS_PER_SECOND: f64 = 10_000.0;
const TENTHS: f64 = 10.0;
/// Chromium's counters of what the page holds now, as `metrics` answers them: Chromium's name
/// and the answer's.
const GAUGES: &[(&str, &str, Unit)] = &[
    ("Nodes", "nodes", Unit::Count),
    ("Documents", "documents", Unit::Count),
    ("Frames", "frames", Unit::Count),
    ("JSEventListeners", "listeners", Unit::Count),
    ("LayoutObjects", "layout_objects", Unit::Count),
    ("JSHeapUsedSize", "js_heap_used_bytes", Unit::Count),
    ("JSHeapTotalSize", "js_heap_total_bytes", Unit::Count),
];
/// Chromium's counters of the page's work, which count only while a session enabled
/// `Performance`, as `measure` answers them.
const ACTIVITY: &[(&str, &str, Unit)] = &[
    ("LayoutCount", "layouts", Unit::Count),
    ("RecalcStyleCount", "style_recalcs", Unit::Count),
    ("LayoutDuration", "layout_ms", Unit::Seconds),
    ("RecalcStyleDuration", "style_ms", Unit::Seconds),
    ("ScriptDuration", "script_ms", Unit::Seconds),
    ("TaskDuration", "task_ms", Unit::Seconds),
];

/// How Chromium counts a counter: a whole number, or seconds the answer gives in milliseconds.
#[derive(Clone, Copy)]
enum Unit {
    Count,
    Seconds,
}

impl Unit {
    fn answered(self, value: f64) -> Value {
        match self {
            Self::Count => json!(value.round() as u64),
            Self::Seconds => json!((value * TENTHS_PER_SECOND).round() / TENTHS),
        }
    }
}
/// Reads the page's timeline. LCP, CLS and INP come only through an observer, which hands over
/// the entries the page buffered so far. The buffer of `event` entries keeps the ones of 104 ms
/// or more, so INP is the longest of those, or of the first input. CLS counts once the page
/// painted, and is the largest session window of shifts the user did not cause.
const VITALS: &str = r#"(async () => {
  const round = (ms) => ms == null ? null : Math.round(ms * 10) / 10;
  const supported = PerformanceObserver.supportedEntryTypes || [];
  const buffered = (type) => new Promise((resolve) => {
    if (!supported.includes(type)) return resolve([]);
    const entries = [];
    const observer = new PerformanceObserver((list) => entries.push(...list.getEntries()));
    observer.observe({ type, buffered: true });
    setTimeout(() => { entries.push(...observer.takeRecords()); observer.disconnect(); resolve(entries); }, 50);
  });
  const [largest, shifts, events, first] = await Promise.all(['largest-contentful-paint', 'layout-shift', 'event', 'first-input'].map(buffered));
  const navigation = performance.getEntriesByType('navigation')[0];
  const paint = Object.fromEntries(performance.getEntriesByType('paint').map((entry) => [entry.name, entry.startTime]));
  const lcp = largest.at(-1);
  const lcpElement = lcp?.element ? lcp.element.tagName.toLowerCase() + (lcp.element.id ? '#' + lcp.element.id : '') : null;
  let cls = 0, session = 0, sessionStart = 0, previous = 0;
  for (const shift of shifts.filter((shift) => !shift.hadRecentInput)) {
    if (session && (shift.startTime - previous >= 1000 || shift.startTime - sessionStart >= 5000)) session = 0;
    if (!session) sessionStart = shift.startTime;
    session += shift.value;
    previous = shift.startTime;
    cls = Math.max(cls, session);
  }
  const interactions = [...events.filter((entry) => entry.interactionId), ...first].map((entry) => entry.duration);
  const painted = paint['first-contentful-paint'] != null;
  return {
    url: location.href,
    navigation: navigation ? {
      type: navigation.type,
      ttfb_ms: round(navigation.responseStart),
      dom_content_loaded_ms: round(navigation.domContentLoadedEventEnd || null),
      load_ms: round(navigation.loadEventEnd || null),
      transfer_bytes: navigation.transferSize,
    } : null,
    first_paint_ms: round(paint['first-paint']),
    first_contentful_paint_ms: round(paint['first-contentful-paint']),
    lcp_ms: round(lcp ? lcp.startTime : null),
    lcp_element: lcpElement,
    cls: painted ? Math.round(cls * 1000) / 1000 : null,
    inp_ms: interactions.length ? round(Math.max(...interactions)) : null,
  };
})()"#;
/// Resolves once the page has had its first contentful paint, or after 2 seconds. Chromium
/// reports a paint only once it reaches the screen, which can be after the load event.
const PAINTED: &str = r#"new Promise((resolve) => {
  const observer = new PerformanceObserver((list) => {
    if (list.getEntriesByName('first-contentful-paint').length) { observer.disconnect(); resolve(true); }
  });
  observer.observe({ type: 'paint', buffered: true });
  setTimeout(() => { observer.disconnect(); resolve(false); }, 2000);
})"#;

/// What `metrics` answers of tab `tab`: Chromium's counters for its page, the page's navigation
/// and paint timing, and its LCP, CLS and an approximate INP. A value the page has not reached,
/// such as a paint of a tab never shown, is `null`.
pub(crate) async fn metrics(browser: &Browser, tab: &str) -> Result<Value, BrowserError> {
    let session = CaptureSession::attach(browser, tab).await?;
    let frame = browser.target_of(tab)?;
    let read = async {
        session.call("Performance.enable", json!({})).await?;
        let counted = session.call("Performance.getMetrics", json!({})).await?;
        let vitals = in_own_world(&session, &frame, VITALS).await?;
        Ok::<_, BrowserError>((counted, vitals))
    };
    let (counted, vitals) = browser
        .unless_dialog(tab, read)
        .await
        .ok_or_else(|| BrowserError::Refused(DIALOG_OPEN.to_owned()))??;
    page_exception(&vitals)?;
    let mut answer = vitals["result"]["value"].clone();
    answer["tab"] = json!(tab);
    answer["counters"] = counters(&counted, GAUGES);
    answer["coverage"] = json!(COVERAGE);
    answer["untrusted"] = json!(true);
    Ok(answer)
}

/// Waits, for at most 2 seconds, until tab `tab`'s page has had its first contentful paint.
pub(crate) async fn painted(browser: &Browser, tab: &str) -> Result<(), BrowserError> {
    let session = CaptureSession::attach(browser, tab).await?;
    let frame = browser.target_of(tab)?;
    let waited = in_own_world(&session, &frame, PAINTED);
    browser
        .unless_dialog(tab, waited)
        .await
        .ok_or_else(|| BrowserError::Refused(DIALOG_OPEN.to_owned()))??;
    Ok(())
}

/// Evaluates `expression` in frame `frame`'s world of [`WORLD`], awaiting the promise it gives.
async fn in_own_world(
    session: &CaptureSession,
    frame: &str,
    expression: &str,
) -> Result<Value, BrowserError> {
    let world = session
        .call(
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": WORLD }),
        )
        .await?;
    Ok(session
        .call(
            "Runtime.evaluate",
            json!({ "expression": expression, "contextId": world["executionContextId"], "awaitPromise": true, "returnByValue": true }),
        )
        .await?)
}

/// The page's work while it lasts, counted on a session of its own, as `measure` reports what
/// its action cost.
pub(crate) struct Activity(CaptureSession);

impl Activity {
    pub(crate) async fn start(browser: &Browser, tab: &str) -> Result<Self, BrowserError> {
        let session = CaptureSession::attach(browser, tab).await?;
        session.call("Performance.enable", json!({})).await?;
        Ok(Self(session))
    }

    /// [`ACTIVITY`] since the start.
    pub(crate) async fn read(self) -> Result<Value, BrowserError> {
        let counted = self.0.call("Performance.getMetrics", json!({})).await?;
        Ok(counters(&counted, ACTIVITY))
    }
}

/// `wanted` of `Performance.getMetrics`'s answer, `null` where Chromium named none.
fn counters(counted: &Value, wanted: &[(&str, &str, Unit)]) -> Value {
    let named: Map<String, Value> = counted["metrics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|metric| Some((metric["name"].as_str()?.to_owned(), metric["value"].clone())))
        .collect();
    wanted
        .iter()
        .map(|(chromium, answered, unit)| {
            let value = named
                .get(*chromium)
                .and_then(Value::as_f64)
                .map_or(Value::Null, |value| unit.answered(value));
            ((*answered).to_owned(), value)
        })
        .collect::<Map<String, Value>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_take_chromiums_names_in_their_units_and_null_where_missing() {
        let counted = json!({ "metrics": [
            { "name": "Nodes", "value": 42.0 },
            { "name": "LayoutCount", "value": 3.0 },
            { "name": "LayoutDuration", "value": 0.012_34 },
            { "name": "Unlisted", "value": 1 },
        ] });

        let (gauges, activity) = (counters(&counted, GAUGES), counters(&counted, ACTIVITY));

        assert_eq!(gauges["nodes"], json!(42));
        assert_eq!(gauges["frames"], Value::Null);
        assert_eq!(activity["layouts"], json!(3));
        assert_eq!(activity["layout_ms"], json!(12.3));
        assert_eq!(activity["script_ms"], Value::Null);
        assert_eq!(gauges.as_object().unwrap().len(), GAUGES.len());
        assert_eq!(activity.as_object().unwrap().len(), ACTIVITY.len());
    }
}
