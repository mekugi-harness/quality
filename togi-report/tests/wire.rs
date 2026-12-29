use serde_json::json;
use togi_report::Report;

#[test]
fn accepts_older_reports_but_never_infers_missing_coverage() {
    let mut input = json!({
        "coverage": {"rendered": 0, "partial": ["/cart"], "blank": [], "failed": []},
        "findings": [{
            "rule": "overflow", "element": "button", "message": "clipped",
            "state": "/cart", "width": 390, "text": "Pay", "count": 1
        }]
    });
    let report: Report = serde_json::from_value(input.clone()).unwrap();
    assert!(report.accepted.is_empty());
    assert_eq!(report.coverage.partial, ["/cart"]);
    assert!(report.findings[0].source.is_none());

    input["coverage"]
        .as_object_mut()
        .unwrap()
        .remove("rendered");
    assert!(serde_json::from_value::<Report>(input).is_err());
}
