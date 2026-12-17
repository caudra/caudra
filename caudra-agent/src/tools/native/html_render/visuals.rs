use jiff::civil::Date;
use serde_json::Value;
use std::{collections::HashSet, slice};

const KIT: &str = concat!(
    r#"<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><style>"#,
    include_str!("kit.css"),
    "</style><script>",
    include_str!("kit.js"),
    "</script>"
);
const LOCAL_ONLY: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">"#;
const MAX_ROWS: usize = 10_000;
const MAX_COLUMNS: usize = 100;
const MAX_POINTS: usize = 5_000;
const MAX_SERIES: usize = 6;
const MAX_PAGE: u64 = 100;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const REDUCE: &str = "Aggregate the rows or use sheet for larger datasets.";
const INVALID_ROWS: &str = "Provide a nonempty rows array of objects with scalar or null values";
const INVALID_X: &str = "Each row needs a string or number at x. Scatter requires numbers.";
const INVALID_Y: &str =
    "Use distinct y keys with numeric values. Omit a value or use null for a gap.";
const INVALID_COLUMNS: &str = "Use distinct columns from the rows as keys or {key, label?, type?}";
const INVALID_PAGE: &str = "pageSize must be an integer from 1 to 100";

pub(super) fn inline(html: &str) -> String {
    format!("{KIT}{html}")
}

fn rows<'a>(input: &'a Value, options: &[&str]) -> Result<&'a [Value], String> {
    let spec = input.as_object().ok_or(INVALID_ROWS)?;
    for key in spec.keys() {
        match key.as_str() {
            "title" | "display" | "rows" | "pageSize" | "search" => (),
            name if options.contains(&name) => (),
            _ => return Err(format!("Unknown option {key:?}")),
        }
    }
    if let Some(size) = input.get("pageSize")
        && !matches!(size.as_u64(), Some(1..=MAX_PAGE))
    {
        return Err(INVALID_PAGE.into());
    }
    if input.get("search").is_some_and(|s| !s.is_boolean()) {
        return Err("search must be a boolean".into());
    }
    let rows = input["rows"].as_array().ok_or(INVALID_ROWS)?;
    if rows.len() > MAX_ROWS {
        return Err(format!("At most {MAX_ROWS} rows. {REDUCE}"));
    }
    let mut keys = HashSet::new();
    for row in rows {
        for (key, value) in row.as_object().ok_or(INVALID_ROWS)? {
            if key.trim().is_empty() || value.is_object() || value.is_array() {
                return Err(INVALID_ROWS.into());
            }
            if (value.is_i64() || value.is_u64())
                && value.as_f64().is_some_and(|n| n.abs() > MAX_SAFE_INTEGER)
            {
                return Err("Use strings for integers outside JavaScript's safe range".into());
            }
            keys.insert(key);
            if keys.len() > MAX_COLUMNS {
                return Err(format!("At most {MAX_COLUMNS} column keys. {REDUCE}"));
            }
        }
    }
    if keys.is_empty() {
        return Err(INVALID_ROWS.into());
    }
    Ok(rows)
}

pub(super) fn chart(input: &Value) -> Result<String, String> {
    let rows = rows(
        input,
        &["type", "x", "y", "unit", "xUnit", "xLabel", "yLabel"],
    )?;
    let scatter = match input["type"].as_str() {
        Some("line" | "bar") => false,
        Some("scatter") => true,
        _ => return Err("Chart type must be line, bar or scatter".into()),
    };
    for key in ["unit", "xUnit", "xLabel", "yLabel"] {
        if input.get(key).is_some_and(|v| !v.is_string()) {
            return Err(format!("{key} must be a string"));
        }
    }
    let x = input["x"].as_str().ok_or(INVALID_X)?;
    for row in rows {
        if !row[x].is_number() && (scatter || !row[x].is_string()) {
            return Err(INVALID_X.into());
        }
    }
    let series = match &input["y"] {
        Value::Array(keys) => keys.as_slice(),
        key => slice::from_ref(key),
    };
    if !(1..=MAX_SERIES).contains(&series.len()) {
        return Err(format!("Provide 1 to {MAX_SERIES} y keys"));
    }
    if rows.len() * series.len() > MAX_POINTS {
        return Err(format!(
            "Rows times series cannot exceed {MAX_POINTS}. {REDUCE}"
        ));
    }
    for (index, key) in series.iter().enumerate() {
        let y = key.as_str().ok_or(INVALID_Y)?;
        if series[..index].contains(key)
            || !rows.iter().any(|row| row[y].is_number())
            || rows
                .iter()
                .any(|row| !row[y].is_number() && !row[y].is_null())
        {
            return Err(INVALID_Y.into());
        }
    }
    Ok(page(input, include_str!("chart.js")))
}

fn is_date(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 10 && s.parse::<Date>().is_ok())
}

pub(super) fn table(input: &Value) -> Result<String, String> {
    let rows = rows(input, &["columns"])?;
    if let Some(columns) = input.get("columns") {
        let columns = columns.as_array().ok_or(INVALID_COLUMNS)?;
        if columns.is_empty() {
            return Err(INVALID_COLUMNS.into());
        }
        let mut keys = HashSet::new();
        for column in columns {
            let key = column
                .as_str()
                .or_else(|| column["key"].as_str())
                .ok_or(INVALID_COLUMNS)?;
            if !keys.insert(key) || !rows.iter().any(|row| row.get(key).is_some()) {
                return Err(INVALID_COLUMNS.into());
            }
            if let Some(fields) = column.as_object()
                && fields.iter().any(|(name, value)| {
                    !matches!(name.as_str(), "key" | "label" | "type") || !value.is_string()
                })
            {
                return Err(INVALID_COLUMNS.into());
            }
            let mut cells = rows.iter().map(|row| &row[key]).filter(|v| !v.is_null());
            match column["type"].as_str() {
                None | Some("text") => (),
                Some("number") if cells.all(Value::is_number) => (),
                Some("date") if cells.all(is_date) => (),
                _ => {
                    return Err(format!(
                        "Column {key:?} must match its type: number, date (YYYY-MM-DD) or text"
                    ));
                }
            }
        }
    }
    Ok(page(input, ""))
}

fn page(input: &Value, chart: &str) -> String {
    // Keep even </script> and <!-- in JSON in the script data state.
    let data = input.to_string().replace('<', "\\u003c");
    let css = include_str!("visuals.css");
    let table = include_str!("table.js");
    format!(
        r#"{LOCAL_ONLY}{KIT}<style>{css}</style><body><main></main>
<script type="application/json" id="spec">{data}</script>
<script>(() => {{
{table}
{chart}
}})()</script>"#
    )
}

#[cfg(test)]
mod tests {
    use super::{
        INVALID_COLUMNS, INVALID_PAGE, INVALID_ROWS, INVALID_X, INVALID_Y, LOCAL_ONLY, MAX_POINTS,
        REDUCE, chart, inline, table,
    };
    use serde_json::{Value, json};
    use test_case::test_case;

    #[test_case(json!({"rows": []}), INVALID_ROWS; "empty")]
    #[test_case(json!({"rows": [{"n": {}}]}), INVALID_ROWS; "nested")]
    #[test_case(json!({"rows": [{"n": 2}], "columns": ["n", "n"]}), INVALID_COLUMNS; "duplicate")]
    #[test_case(json!({"rows": [{"n": 2}], "columns": ["m"]}), INVALID_COLUMNS; "missing")]
    #[test_case(json!({"rows": [{"n": 2}], "pageSize": 101}), INVALID_PAGE; "page_limit")]
    fn invalid_table(spec: Value, error: &str) {
        assert_eq!(table(&spec).unwrap_err(), error);
    }

    #[test_case("line", json!(["a", "b"]), None; "gaps")]
    #[test_case("bar", json!("b"), None; "leading_gap")]
    #[test_case("line", json!("x"), Some(INVALID_Y); "text_series")]
    #[test_case("line", json!("c"), Some(INVALID_Y); "missing_series")]
    #[test_case("scatter", json!("a"), Some(INVALID_X); "text_x")]
    fn series(kind: &str, y: Value, error: Option<&str>) {
        let rows = json!([{"x":"a","a":-2},{"x":"b","a":null,"b":0}]);
        let spec = json!({"type":kind,"rows":rows,"x":"x","y":y});
        assert_eq!(chart(&spec).err().as_deref(), error);
    }

    #[test]
    fn no_sampling() {
        let rows = vec![json!({"x":1,"a":0,"b":-1}); MAX_POINTS / 2 + 1];
        let spec = json!({"rows":rows,"type":"scatter","x":"x","y":["a","b"]});
        assert!(chart(&spec).unwrap_err().contains(REDUCE));
    }

    #[test]
    fn helper_data_cannot_end_the_script() {
        let attack = "<!--</ScRiPt><img src=x onerror=alert(1)>";
        let spec = json!({"rows":[{"__proto__":attack,"d":"2024-02-29"}],"columns":["__proto__",{"key":"d","type":"date","label":attack}]});
        let html = table(&spec).unwrap();
        assert!(html.starts_with(LOCAL_ONLY));
        let (_, tail) = html.split_once("id=\"spec\">").unwrap();
        let (data, _) = tail.split_once("</script>").unwrap();
        assert!(!data.contains('<'));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), spec);
        assert!(!inline(attack).contains(LOCAL_ONLY));
        assert!(inline(attack).ends_with(attack));
    }
}
