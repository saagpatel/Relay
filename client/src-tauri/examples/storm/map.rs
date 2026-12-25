//! The map page: one small window per night, red for failure (map.html). It is
//! one file with its data inside, and works without a network.

use std::collections::BTreeMap;

use serde_json::{json, Value};

/// `rows` by seed. A seed without a row is drawn as an empty window.
pub fn page(rows: &BTreeMap<u64, Value>, first_seed: u64, nights: u64) -> String {
    let summary = format!(
        "{} of {nights} nights ran, seeds {first_seed} to {}.",
        rows.len(),
        first_seed + nights.saturating_sub(1)
    );
    // No "<" in the data, so that nothing in it can end the script element.
    let data = json!({
        "first": first_seed,
        "nights": nights,
        "rows": rows.values().collect::<Vec<_>>(),
    })
    .to_string()
    .replace('<', "\\u003c");
    include_str!("map.html")
        .replace("__SUMMARY__", &summary)
        .replace("__DATA__", &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_holds_every_row_and_no_row_can_break_out_of_it() {
        let rows = BTreeMap::from([
            (3, json!({"seed": 3, "red": false})),
            (
                4,
                json!({"seed": 4, "red": true, "sender": "</script><b>x"}),
            ),
        ]);
        let html = page(&rows, 3, 5);
        assert!(html.contains("2 of 5 nights ran, seeds 3 to 7."));
        assert!(!html.contains("</script><b>"));
        let start = html.find("application/json\">").unwrap() + "application/json\">".len();
        let end = start + html[start..].find("</script>").unwrap();
        let data: Value = serde_json::from_str(&html[start..end]).unwrap();
        assert_eq!(data["rows"].as_array().unwrap().len(), 2);
        assert_eq!(data["rows"][1]["sender"], "</script><b>x");
        assert_eq!(data["nights"], 5);
    }
}
