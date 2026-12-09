//! Depth and length limits across SQL and JSON parsers.

#[test]
fn parser_depth_limits_fail_cleanly() {
    let deep_expr = format!("SELECT {}1{}", "(".repeat(200), ")".repeat(200));
    assert!(cairn_sql::parse_sql(&deep_expr).is_err());
    let deep_json = format!("{}{}", "[".repeat(200), "]".repeat(200));
    assert!(cairn_server::json::parse(&deep_json).is_err());
    let long_sql = "x".repeat(300 * 1024);
    assert!(cairn_sql::parse_sql(&long_sql).is_err());
    let many_in = format!(
        "SELECT * FROM t WHERE x IN ({})",
        (0..2000)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    assert!(cairn_sql::parse_sql(&many_in).is_err());
    let ok = format!("SELECT {}1{}", "(".repeat(20), ")".repeat(20));
    assert!(cairn_sql::parse_sql(&ok).is_ok());
}
