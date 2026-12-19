use super::{force_zero_scaling, monitor_scale};

#[test]
fn gpui_host_force_zero_scaling_reads_the_value_not_the_set_flag() {
    for (reply, expected) in [
        (r#"{"bool":true,"set":false}"#, true),
        (r#"{"bool":false,"set":true}"#, false),
        (r#"{"int":1}"#, true),
        (r#"{"int":0}"#, false),
    ] {
        let actual = force_zero_scaling(reply.as_bytes());
        assert_eq!(actual, Some(expected), "{reply}");
    }
}

#[test]
fn gpui_host_force_zero_scaling_rejects_missing_or_invalid_values() {
    for reply in [
        "not json",
        r#"{"set":true}"#,
        r#"{"bool":"true"}"#,
        r#"{"int":-1}"#,
        r#"{"int":2}"#,
    ] {
        assert_eq!(force_zero_scaling(reply.as_bytes()), None, "{reply}");
    }
}

#[test]
fn gpui_host_monitor_scale_uses_the_only_active_output_even_without_focus() {
    let reply = br#"[
        {"scale":2,"disabled":true,"focused":true},
        {"name":"eDP-1","scale":1.2,"focused":false}
    ]"#;
    assert_eq!(monitor_scale(reply), Some(1.2));
    assert_eq!(monitor_scale(br#"[{"scale":1.0}]"#), Some(1.0));
}

#[test]
fn gpui_host_monitor_scale_requires_unique_focus_among_active_outputs() {
    let reply = br#"[{"scale":1,"focused":false},{"scale":1.2,"focused":true}]"#;
    assert_eq!(monitor_scale(reply), Some(1.2));
    for reply in [
        r#"[{"scale":1,"focused":false},{"scale":1.2,"focused":false}]"#,
        r#"[{"scale":1,"focused":true},{"scale":1.2,"focused":true}]"#,
        r#"[{"scale":1,"focused":false},{"scale":0,"focused":true}]"#,
    ] {
        assert_eq!(monitor_scale(reply.as_bytes()), None, "{reply}");
    }
}

#[test]
fn gpui_host_monitor_scale_rejects_invalid_replies_and_out_of_range_scales() {
    assert_eq!(monitor_scale(br#"[{"scale":0.25}]"#), Some(0.25));
    assert_eq!(monitor_scale(br#"[{"scale":8}]"#), Some(8.0));
    for reply in [
        "not json",
        r#"{"scale":1}"#,
        "[]",
        "[{}]",
        r#"[{"scale":1,"disabled":true}]"#,
        r#"[{"scale":"1.2"}]"#,
        r#"[{"scale":0.24}]"#,
        r#"[{"scale":8.01}]"#,
        r#"[{"scale":1e100}]"#,
    ] {
        assert_eq!(monitor_scale(reply.as_bytes()), None, "{reply}");
    }
}
