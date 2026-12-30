//! Generates and validates `config.schema.json` (JSON Schema draft-07) using
//! `schemars` derives on config types plus a compact table for runtime-only
//! validation rules, catalogs, and legacy forms.
//!
//! Regenerate the committed schema with:
//! ```powershell
//! cargo test -p leopardwm-daemon --bin leopardwm config::config_schema::regenerate_config_schema -- --ignored --exact
//! ```

use super::{
    CenterColumnsConfig, CenterColumnsSetting, Config, DEPRECATED_HOTKEY_COMMANDS,
    HOTKEY_COMMAND_RENAMES, MAX_ANIMATION_DURATION_MS, MAX_DIAGNOSTIC_CAPTURE_SECS,
};
use schemars::generate::SchemaSettings;
use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde_json::{json, Map, Number, Value};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const SCHEMA_ID: &str =
    "https://raw.githubusercontent.com/jcardama/LeopardWM/main/config.schema.json";
const MAX_LAYOUT_GAP: i32 = 65_535;
const HEX_COLOR_PATTERN: &str = "^[0-9A-Fa-f]{6}$";
const POSITIVE_NUM_PATTERN: &str =
    r"\+?(?:[0-9]*[1-9][0-9]*(?:\.[0-9]*)?|0*\.[0-9]*[1-9][0-9]*)(?:[eE][+-]?[0-9]+)?";
const LOG_LEVELS: &[&str] = &["trace", "debug", "info", "warn", "error"];
const BORDER_POSITIONS: &[&str] = &["outside", "inside"];
const FOCUS_LOCK_NAMED: &[&str] = &["none", "Ctrl", "Alt", "Shift", "Win"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("daemon crate must sit at crates/daemon")
        .to_path_buf()
}

fn schema_path() -> PathBuf {
    repo_root().join("config.schema.json")
}

/// Captures exact `#[serde(rename_all)]` variant names from an external crate's
/// `Deserialize` enum without duplicating them or parsing source files.
fn serde_enum_variants<T: for<'de> serde::Deserialize<'de>>() -> &'static [&'static str] {
    struct Capture<'a>(&'a mut Option<&'static [&'static str]>);
    impl<'de> serde::Deserializer<'de> for Capture<'_> {
        type Error = serde::de::value::Error;
        fn deserialize_any<V: serde::de::Visitor<'de>>(
            self,
            _: V,
        ) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("not an enum"))
        }
        fn deserialize_enum<V: serde::de::Visitor<'de>>(
            self,
            _name: &'static str,
            variants: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Self::Error> {
            *self.0 = Some(variants);
            Err(serde::de::Error::custom("captured"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct identifier ignored_any
        }
    }
    let mut variants = None;
    let _ = T::deserialize(Capture(&mut variants));
    variants.expect("external enum must invoke deserialize_enum")
}

pub(super) struct EasingSchema;

impl JsonSchema for EasingSchema {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Easing")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let variants = serde_enum_variants::<leopardwm_core_layout::Easing>();
        json_schema!({ "type": "string", "enum": variants })
    }
}

pub(super) struct WorkspaceSelector;

impl JsonSchema for WorkspaceSelector {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("workspace_selector")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let ws = r"\+?0*[1-9]";
        let item = format!(r"{ws}(?:\s*-\s*{ws})?");
        let pat = format!(r"^\s*(?:{item})?(?:\s*,\s*(?:{item})?)*\s*$");
        json_schema!({
            "description": "Target workspace number(s) (1-9): single number, array of numbers, comma-separated string/ranges, or array of strings.",
            "anyOf": [
                { "type": "integer", "minimum": 1, "maximum": 9 },
                { "type": "array", "items": { "type": "integer", "minimum": 1, "maximum": 9 } },
                { "type": "string", "pattern": pat },
                { "type": "array", "items": { "type": "string", "pattern": pat } }
            ]
        })
    }
}

pub(super) struct RowSplit;

impl JsonSchema for RowSplit {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("row_split")
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let max_rows = leopardwm_core_layout::MAX_ROWS;
        let entry = format!(r"{POSITIVE_NUM_PATTERN}(?:\s*/\s*{POSITIVE_NUM_PATTERN})?\s*%?");
        let single = format!(r"^\s*{entry}\s*$");
        let csv = format!(
            r"^\s*(?:,\s*)*(?:{entry}(?:\s*,\s*(?:,\s*)*{entry}){{0,{}}})?(?:\s*,)*\s*$",
            max_rows - 1
        );
        json_schema!({
            "description": format!("Row split as percentages, fractions, or positive weights, top to bottom (1-{max_rows} rows). Accepts a comma-separated string, an array of strings, or an array of positive numbers."),
            "anyOf": [
                { "type": "string", "pattern": csv },
                { "type": "array", "minItems": 1, "maxItems": max_rows, "items": { "type": "string", "pattern": single } },
                { "type": "array", "minItems": 1, "maxItems": max_rows, "items": { "type": "number", "exclusiveMinimum": 0 } }
            ]
        })
    }
}

impl JsonSchema for CenterColumnsSetting {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("CenterColumnsSetting")
    }
    fn json_schema(gen: &mut SchemaGenerator) -> Schema {
        let mode = gen.subschema_for::<CenterColumnsConfig>();
        json_schema!({
            "type": "object",
            "properties": {
                "center_columns": mode,
                "center_single_column": {
                    "type": "boolean",
                    "deprecated": true,
                    "description": "Legacy boolean alias for `center_columns` (`true` = \"single\", `false` = \"off\"). `center_columns` takes precedence when both are set."
                }
            }
        })
    }
}

fn supported_locales() -> Vec<String> {
    let dir = repo_root().join("crates/daemon/locales");
    let mut locales: Vec<String> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|e| e == "toml"))
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    locales.sort();
    for loc in &locales {
        assert!(crate::locale::is_supported(loc), "unsupported locale {loc}");
    }
    locales
}

fn focus_lock_modifiers() -> Vec<String> {
    let mut values: Vec<String> = FOCUS_LOCK_NAMED.iter().map(|s| s.to_string()).collect();
    for n in 1..=24u32 {
        let name = format!("F{n}");
        if leopardwm_platform_win32::parse_vk(&name)
            .is_some_and(|vk| leopardwm_platform_win32::fn_mod_bit(vk).is_some())
        {
            values.push(name);
        }
    }
    values
}

/// Modifier names accepted in `behavior.drag_modifier`.
pub(crate) const DRAG_MODIFIER_NAMES: &[&str] = &[
    "ctrl", "control", "lctrl", "rctrl", "alt", "menu", "lalt", "ralt", "shift", "lshift",
    "rshift", "win", "super", "meta", "lwin", "rwin",
];

/// "none", nothing, or modifier names joined by `+`, in any case.
fn drag_modifier_pattern() -> String {
    let names: Vec<String> = DRAG_MODIFIER_NAMES.iter().map(|s| s.to_string()).collect();
    let name = variant_regex(&names, false);
    let name = name.trim_start_matches('^').trim_end_matches('$');
    let none = variant_regex(&["none".to_string()], false);
    let none = none.trim_start_matches('^').trim_end_matches('$');
    format!(r"^\s*(?:{none}|{name}(?:\s*\+\s*{name})*)?\s*$")
}

fn variant_regex(values: &[String], sep_flexible: bool) -> String {
    let alts: Vec<String> = values
        .iter()
        .map(|v| {
            v.chars()
                .map(|c| {
                    if c.is_ascii_alphabetic() {
                        format!("[{}{}]", c.to_ascii_uppercase(), c.to_ascii_lowercase())
                    } else if sep_flexible && (c == '_' || c == '-') {
                        "[_-]".to_string()
                    } else if r"\^$.|?*+()[]{}".contains(c) {
                        format!(r"\{c}")
                    } else {
                        c.to_string()
                    }
                })
                .collect()
        })
        .collect();
    format!("^({})$", alts.join("|"))
}

fn strip_toml_nulls(val: &mut Value) {
    match val {
        Value::Object(map) => {
            if let Some(Value::Array(types)) = map.get_mut("type") {
                types.retain(|t| t.as_str() != Some("null"));
                if types.len() == 1 {
                    let single = types.remove(0);
                    map.insert("type".into(), single);
                }
            }
            if matches!(map.get("default"), Some(Value::Null)) {
                map.remove("default");
            }
            for (k, v) in map.iter_mut() {
                if k == "default" {
                    if let Value::Object(def_map) = v {
                        strip_null_fields(def_map);
                    }
                    continue;
                }
                if (k == "anyOf" || k == "oneOf") && v.is_array() {
                    if let Value::Array(branches) = v {
                        branches.retain(|b| b != &json!({ "type": "null" }));
                    }
                }
                strip_toml_nulls(v);
            }
            for key in ["anyOf", "oneOf"] {
                let single = map
                    .get_mut(key)
                    .and_then(Value::as_array_mut)
                    .filter(|b| b.len() == 1)
                    .map(|b| b.remove(0));
                if let Some(only) = single {
                    map.remove(key);
                    if let Value::Object(only_map) = only {
                        for (ok, ov) in only_map {
                            map.entry(ok).or_insert(ov);
                        }
                    }
                }
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                strip_toml_nulls(v);
            }
        }
        _ => {}
    }
}

fn formats_to_bounds(val: &mut Value) {
    match val {
        Value::Object(map) => {
            if let Some(fmt) = map
                .remove("format")
                .and_then(|v| v.as_str().map(str::to_owned))
            {
                match fmt.as_str() {
                    "uint8" => {
                        map.entry("minimum").or_insert(json!(0));
                        map.entry("maximum").or_insert(json!(u8::MAX));
                    }
                    "uint16" => {
                        map.entry("minimum").or_insert(json!(0));
                        map.entry("maximum").or_insert(json!(u16::MAX));
                    }
                    "uint32" => {
                        map.entry("minimum").or_insert(json!(0));
                        map.entry("maximum").or_insert(json!(u32::MAX));
                    }
                    "uint64" => {
                        map.entry("minimum").or_insert(json!(0));
                        map.entry("maximum").or_insert(json!(u64::MAX));
                    }
                    "uint" => {
                        map.entry("minimum").or_insert(json!(0));
                    }
                    "int32" => {
                        map.entry("minimum").or_insert(json!(i32::MIN));
                        map.entry("maximum").or_insert(json!(i32::MAX));
                    }
                    "double" | "float" => {}
                    other => panic!("unhandled schemars format '{other}'"),
                }
            }
            for v in map.values_mut() {
                formats_to_bounds(v);
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                formats_to_bounds(v);
            }
        }
        _ => {}
    }
}

fn strip_null_fields(map: &mut Map<String, Value>) {
    map.retain(|_, v| !v.is_null());
    for v in map.values_mut() {
        if let Value::Object(inner) = v {
            strip_null_fields(inner);
        }
    }
}

fn prop_mut<'a>(
    defs: &'a mut Map<String, Value>,
    ty: &str,
    field: &str,
) -> &'a mut Map<String, Value> {
    defs.get_mut(ty)
        .and_then(Value::as_object_mut)
        .and_then(|s| s.get_mut("properties"))
        .and_then(Value::as_object_mut)
        .and_then(|p| p.get_mut(field))
        .and_then(Value::as_object_mut)
        .unwrap_or_else(|| panic!("missing schema property {ty}.{field}"))
}

fn set_bounds(prop: &mut Map<String, Value>, min: Option<f64>, max: Option<f64>) {
    if let Some(min) = min {
        prop.insert("minimum".into(), json!(min));
    }
    if let Some(max) = max {
        prop.insert("maximum".into(), json!(max));
    }
}

fn set_int_bounds(prop: &mut Map<String, Value>, min: Option<i64>, max: Option<i64>) {
    if let Some(min) = min {
        prop.insert("minimum".into(), json!(min));
    }
    if let Some(max) = max {
        prop.insert("maximum".into(), json!(max));
    }
}

fn set_case_insensitive_enum(prop: &mut Map<String, Value>, values: &[String]) {
    prop.remove("type");
    prop.insert(
        "anyOf".into(),
        json!([
            { "type": "string", "enum": values },
            { "type": "string", "pattern": variant_regex(values, false) }
        ]),
    );
}

fn apply_overrides(root: &mut Map<String, Value>) {
    // Use Config::default() (null-stripped) so root and nested defaults reflect live values.
    let mut default_cfg = serde_json::to_value(Config::default()).expect("serialize default");
    if let Value::Object(ref mut m) = default_cfg {
        strip_null_fields(m);
    }
    if let Some(props) = root.get_mut("properties").and_then(Value::as_object_mut) {
        for (k, v) in props.iter_mut() {
            if let (Some(obj), Some(def)) = (v.as_object_mut(), default_cfg.get(k)) {
                obj.insert("default".into(), def.clone());
            }
        }
    }

    let defs = root
        .get_mut("definitions")
        .and_then(Value::as_object_mut)
        .expect("definitions map");

    // Hotkey / gesture action definitions derived from live IPC catalog + config constants.
    apply_action_defs(defs);
    apply_field_constraints(defs);
    apply_legacy_and_conditionals(defs);

    // Sync nested struct defaults from Config::default().
    for (section, def_name) in [
        ("layout", "LayoutConfig"),
        ("appearance", "AppearanceConfig"),
        ("behavior", "BehaviorConfig"),
        ("hotkeys", "HotkeyConfig"),
        ("gestures", "GestureConfig"),
        ("snap_hints", "SnapHintConfig"),
        ("animation", "AnimationConfig"),
        ("workspaces", "WorkspacesConfig"),
        ("overview", "OverviewConfig"),
        ("glazewm_compat", "GlazewmCompatConfig"),
    ] {
        if let Some(sec_default) = default_cfg.get(section).and_then(Value::as_object) {
            if let Some(props) = defs[def_name]
                .get_mut("properties")
                .and_then(Value::as_object_mut)
            {
                for (field, val) in sec_default {
                    if let Some(prop) = props.get_mut(field).and_then(Value::as_object_mut) {
                        prop.insert("default".into(), val.clone());
                    }
                }
            }
        }
    }
}

fn apply_action_defs(defs: &mut Map<String, Value>) {
    let hotkey_ids: Vec<String> = leopardwm_ipc::hotkeys::hotkey_catalog()
        .into_iter()
        .map(|a| a.id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let deprecated_ids: Vec<String> = DEPRECATED_HOTKEY_COMMANDS
        .iter()
        .map(|s| (*s).to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let renamed_ids: Vec<String> = HOTKEY_COMMAND_RENAMES
        .iter()
        .map(|(old, _)| (*old).to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    defs.insert(
        "hotkey_action".into(),
        json!({
            "type": "string",
            "description": "Bindable action ID from the LeopardWM hotkey catalog.",
            "enum": hotkey_ids
        }),
    );
    defs.insert(
        "hotkey_action_variant".into(),
        json!({
            "type": "string",
            "description": "Case-insensitive or hyphenated equivalent of a catalog action ID.",
            "pattern": variant_regex(&hotkey_ids, true)
        }),
    );
    defs.insert(
        "renamed_hotkey_action".into(),
        json!({
            "type": "string",
            "deprecated": true,
            "description": "Renamed hotkey action accepted for backward compatibility.",
            "enum": renamed_ids
        }),
    );
    defs.insert(
        "renamed_hotkey_action_variant".into(),
        json!({
            "type": "string",
            "deprecated": true,
            "description": "Case-insensitive or hyphenated equivalent of a renamed hotkey action.",
            "pattern": variant_regex(&renamed_ids, true)
        }),
    );
    defs.insert(
        "deprecated_hotkey_action".into(),
        json!({
            "type": "string",
            "deprecated": true,
            "description": "Deprecated hotkey action stripped during binding migration (exact lowercase, bindings only).",
            "enum": deprecated_ids
        }),
    );
}

fn apply_field_constraints(defs: &mut Map<String, Value>) {
    // Compact table of non-derived integer bounds.
    let anim_max = MAX_ANIMATION_DURATION_MS as i64;
    let gap_max = MAX_LAYOUT_GAP as i64;
    for (ty, field, min, max) in [
        ("LayoutConfig", "gap", Some(0), Some(gap_max)),
        ("LayoutConfig", "outer_gap_left", Some(0), Some(gap_max)),
        ("LayoutConfig", "outer_gap_right", Some(0), Some(gap_max)),
        ("LayoutConfig", "outer_gap_top", Some(0), Some(gap_max)),
        ("LayoutConfig", "outer_gap_bottom", Some(0), Some(gap_max)),
        ("LayoutConfig", "outer_gap", Some(0), Some(gap_max)),
        ("LayoutConfig", "default_width_preset", Some(1), None),
        (
            "LayoutConfig",
            "secondary_default_width_preset",
            Some(1),
            None,
        ),
        ("RowsConfig", "gap", Some(0), Some(gap_max)),
        ("AppearanceConfig", "tab_strip_height", Some(16), Some(64)),
        ("BehaviorConfig", "move_step", Some(1), Some(1000)),
        (
            "AnimationConfig",
            "layout_duration_ms",
            Some(0),
            Some(anim_max),
        ),
        (
            "AnimationConfig",
            "workspace_switch_duration_ms",
            Some(0),
            Some(anim_max),
        ),
        (
            "AnimationConfig",
            "scroll_duration_ms",
            Some(0),
            Some(anim_max),
        ),
        (
            "AnimationConfig",
            "overview_duration_ms",
            Some(0),
            Some(anim_max),
        ),
        (
            "GestureConfig",
            "diagnostic_capture_secs",
            Some(0),
            Some(MAX_DIAGNOSTIC_CAPTURE_SECS as i64),
        ),
        ("WindowRule", "match_max_width", Some(1), None),
        ("WindowRule", "match_max_height", Some(1), None),
        ("WindowRule", "open_on_workspace", Some(1), Some(9)),
        ("WindowRule", "open_in_column", Some(1), None),
        (
            "WindowRule",
            "row",
            Some(1),
            Some(leopardwm_core_layout::MAX_ROWS as i64),
        ),
    ] {
        set_int_bounds(prop_mut(defs, ty, field), min, max);
    }

    set_bounds(
        prop_mut(defs, "OverviewConfig", "zoom"),
        Some(super::MIN_OVERVIEW_ZOOM),
        Some(super::MAX_OVERVIEW_ZOOM),
    );
    set_bounds(
        prop_mut(defs, "WindowRule", "column_width"),
        Some(0.05),
        Some(1.0),
    );
    prop_mut(defs, "LayoutConfig", "width_presets").insert("minItems".into(), json!(1));
    prop_mut(defs, "LayoutConfig", "height_presets").insert("minItems".into(), json!(1));

    for legacy in [
        "outer_gap",
        "default_column_width",
        "min_column_width",
        "max_column_width",
    ] {
        prop_mut(defs, "LayoutConfig", legacy).insert("deprecated".into(), json!(true));
    }

    // Hex RGB colors.
    for (ty, field) in [
        ("AppearanceConfig", "active_border_color"),
        ("AppearanceConfig", "tab_strip_bg"),
        ("AppearanceConfig", "tab_strip_active_bg"),
        ("AppearanceConfig", "tab_strip_active_text"),
        ("AppearanceConfig", "tab_strip_inactive_text"),
        ("OverviewConfig", "backdrop_color"),
        ("WindowRule", "border_color"),
    ] {
        let p = prop_mut(defs, ty, field);
        p.insert("pattern".into(), json!(HEX_COLOR_PATTERN));
        p.insert("minLength".into(), json!(6));
        p.insert("maxLength".into(), json!(6));
    }

    // Enumerated and case-insensitive strings.
    prop_mut(defs, "AppearanceConfig", "language")
        .insert("enum".into(), json!(supported_locales()));
    prop_mut(defs, "AppearanceConfig", "active_border_position")
        .insert("enum".into(), json!(BORDER_POSITIONS));
    let log_levels: Vec<String> = LOG_LEVELS.iter().map(|s| s.to_string()).collect();
    set_case_insensitive_enum(prop_mut(defs, "BehaviorConfig", "log_level"), &log_levels);
    set_case_insensitive_enum(
        prop_mut(defs, "BehaviorConfig", "focus_lock_modifier"),
        &focus_lock_modifiers(),
    );
    prop_mut(defs, "BehaviorConfig", "drag_modifier")
        .insert("pattern".into(), json!(drag_modifier_pattern()));
}

fn apply_legacy_and_conditionals(defs: &mut Map<String, Value>) {
    // Ensure `workspace` alias exists alongside `workspaces`.
    let ws_props = defs["WorkspaceRowsConfig"]["properties"]
        .as_object()
        .cloned()
        .expect("WorkspaceRowsConfig properties");
    if !ws_props.contains_key("workspace") {
        let mut alias = ws_props["workspaces"].clone();
        if let Some(obj) = alias.as_object_mut() {
            obj.remove("default");
            let desc = obj
                .get("description")
                .and_then(Value::as_str)
                .map(|d| format!("Alias for `workspaces`. {d}"))
                .unwrap_or_else(|| "Alias for `workspaces`.".to_string());
            obj.insert("description".into(), json!(desc));
        }
        defs["WorkspaceRowsConfig"]["properties"]
            .as_object_mut()
            .unwrap()
            .insert("workspace".into(), alias);
    }

    // BehaviorConfig custom deserialization: bool alias for workspace_edge_wrap & legacy key.
    let edge = prop_mut(defs, "BehaviorConfig", "workspace_edge_wrap");
    edge.remove("$ref");
    edge.remove("allOf");
    edge.insert(
        "anyOf".into(),
        json!([
            { "$ref": "#/definitions/WorkspaceEdgeWrap" },
            { "type": "boolean" }
        ]),
    );
    defs["BehaviorConfig"]["properties"]
        .as_object_mut()
        .unwrap()
        .insert(
            "hide_offscreen_taskbar_buttons".into(),
            json!({
                "type": "boolean",
                "deprecated": true,
                "description": "Legacy boolean alias for `taskbar_buttons` (`true` = \"hide_offscreen\", `false` = \"show_all\"). `taskbar_buttons` takes precedence when both are set."
            }),
        );

    // Hotkey bindings (additionalProperties), disabled, and gesture actions.
    defs["HotkeyConfig"].as_object_mut().unwrap().insert(
        "additionalProperties".into(),
        json!({
            "anyOf": [
                { "$ref": "#/definitions/hotkey_action" },
                { "$ref": "#/definitions/hotkey_action_variant" },
                { "$ref": "#/definitions/renamed_hotkey_action" },
                { "$ref": "#/definitions/renamed_hotkey_action_variant" },
                { "$ref": "#/definitions/deprecated_hotkey_action" }
            ]
        }),
    );
    prop_mut(defs, "HotkeyConfig", "disabled").insert(
        "items".into(),
        json!({
            "anyOf": [
                { "$ref": "#/definitions/hotkey_action" },
                { "$ref": "#/definitions/hotkey_action_variant" },
                { "$ref": "#/definitions/renamed_hotkey_action" },
                { "$ref": "#/definitions/renamed_hotkey_action_variant" }
            ]
        }),
    );
    for g_field in [
        "swipe_left",
        "swipe_right",
        "swipe_up",
        "swipe_down",
        "scroll_up",
        "scroll_down",
    ] {
        let gp = prop_mut(defs, "GestureConfig", g_field);
        gp.remove("type");
        gp.insert(
            "anyOf".into(),
            json!([
                { "$ref": "#/definitions/hotkey_action" },
                { "$ref": "#/definitions/hotkey_action_variant" },
                { "$ref": "#/definitions/renamed_hotkey_action" },
                { "$ref": "#/definitions/renamed_hotkey_action_variant" },
                { "const": "" }
            ]),
        );
    }

    // Conditional bounds.
    defs["BehaviorConfig"].as_object_mut().unwrap().insert(
        "allOf".into(),
        json!([{
            "if": {
                "properties": { "focus_follows_mouse": { "const": true } },
                "required": ["focus_follows_mouse"]
            },
            "then": {
                "properties": { "focus_follows_mouse_delay_ms": { "minimum": 50 } }
            }
        }]),
    );
    defs["SnapHintConfig"].as_object_mut().unwrap().insert(
        "allOf".into(),
        json!([{
            "if": {
                "not": {
                    "properties": { "enabled": { "const": false } },
                    "required": ["enabled"]
                }
            },
            "then": {
                "properties": { "duration_ms": { "minimum": 50 } }
            }
        }]),
    );
    defs["WindowRule"].as_object_mut().unwrap().insert(
        "allOf".into(),
        json!([{
            "if": {
                "properties": { "action": { "const": "float" } },
                "required": ["action"]
            },
            "then": {
                "not": { "required": ["row"] }
            }
        }]),
    );
}

fn generate_schema() -> Value {
    let settings = SchemaSettings::draft07();
    let generator = settings.into_generator();
    let mut val = serde_json::to_value(generator.into_root_schema_for::<Config>())
        .expect("serialize generated schema");
    strip_toml_nulls(&mut val);
    formats_to_bounds(&mut val);
    let root = val.as_object_mut().expect("root schema must be object");
    root.insert("$id".into(), json!(SCHEMA_ID));
    root.insert("title".into(), json!("LeopardWM Configuration"));
    root.insert(
        "description".into(),
        json!("JSON Schema (draft-07) for LeopardWM config.toml. Generated from daemon definitions and validation rules."),
    );
    apply_overrides(root);
    val
}

fn format_schema(schema: &Value) -> String {
    let mut out = serde_json::to_string_pretty(schema).expect("format schema JSON");
    out.push('\n');
    out
}

fn toml_to_json(val: &toml::Value) -> Value {
    match val {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => Value::Number(Number::from(*i)),
        toml::Value::Float(f) => Number::from_f64(*f)
            .map(Value::Number)
            .expect("non-finite float in TOML"),
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Datetime(dt) => Value::String(dt.to_string()),
        toml::Value::Array(arr) => Value::Array(arr.iter().map(toml_to_json).collect()),
        toml::Value::Table(tbl) => tbl
            .iter()
            .map(|(k, v)| (k.clone(), toml_to_json(v)))
            .collect::<Map<_, _>>()
            .into(),
    }
}

fn validate_instance(
    root: &Value,
    schema: &Value,
    instance: &Value,
    path: &str,
) -> Result<(), String> {
    let obj = schema
        .as_object()
        .ok_or_else(|| format!("{path}: schema must be object"))?;
    for key in obj.keys() {
        match key.as_str() {
            "$schema"
            | "$id"
            | "title"
            | "description"
            | "default"
            | "deprecated"
            | "writeOnly"
            | "definitions"
            | "$ref"
            | "type"
            | "properties"
            | "required"
            | "additionalProperties"
            | "items"
            | "minItems"
            | "maxItems"
            | "enum"
            | "const"
            | "minimum"
            | "maximum"
            | "exclusiveMinimum"
            | "pattern"
            | "minLength"
            | "maxLength"
            | "anyOf"
            | "oneOf"
            | "allOf"
            | "if"
            | "then"
            | "else"
            | "not" => {}
            other => panic!("validator does not implement schema keyword '{other}' at {path}"),
        }
    }

    if let Some(ref_val) = obj.get("$ref").and_then(Value::as_str) {
        let name = ref_val
            .strip_prefix("#/definitions/")
            .unwrap_or_else(|| panic!("unsupported $ref '{ref_val}'"));
        return validate_instance(root, &root["definitions"][name], instance, path);
    }
    if let Some(expected_type) = obj.get("type").and_then(Value::as_str) {
        let ok = match expected_type {
            "object" => instance.is_object(),
            "array" => instance.is_array(),
            "string" => instance.is_string(),
            "boolean" => instance.is_boolean(),
            "integer" => instance.is_i64() || instance.is_u64(),
            "number" => instance.is_number(),
            other => panic!("unsupported JSON Schema type '{other}'"),
        };
        if !ok {
            return Err(format!("{path}: expected {expected_type}, got {instance}"));
        }
    }
    if let Some(c) = obj.get("const") {
        if instance != c {
            return Err(format!("{path}: expected const {c}, got {instance}"));
        }
    }
    if let Some(en) = obj.get("enum").and_then(Value::as_array) {
        if !en.contains(instance) {
            return Err(format!("{path}: {instance} not in enum {en:?}"));
        }
    }
    if let Some(n) = instance.as_f64() {
        if obj
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|min| n < min)
        {
            return Err(format!("{path}: {n} < minimum"));
        }
        if obj
            .get("maximum")
            .and_then(Value::as_f64)
            .is_some_and(|max| n > max)
        {
            return Err(format!("{path}: {n} > maximum"));
        }
        if obj
            .get("exclusiveMinimum")
            .and_then(Value::as_f64)
            .is_some_and(|min| n <= min)
        {
            return Err(format!("{path}: {n} <= exclusiveMinimum"));
        }
    }
    if let Some(s) = instance.as_str() {
        let len = s.chars().count() as u64;
        if obj
            .get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| len < m)
        {
            return Err(format!("{path}: len {len} < minLength"));
        }
        if obj
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| len > m)
        {
            return Err(format!("{path}: len {len} > maxLength"));
        }
        if let Some(pat) = obj.get("pattern").and_then(Value::as_str) {
            if !regex::Regex::new(pat).unwrap().is_match(s) {
                return Err(format!("{path}: '{s}' does not match /{pat}/"));
            }
        }
    }
    if let Some(arr) = instance.as_array() {
        let len = arr.len() as u64;
        if obj
            .get("minItems")
            .and_then(Value::as_u64)
            .is_some_and(|m| len < m)
        {
            return Err(format!("{path}: len {len} < minItems"));
        }
        if obj
            .get("maxItems")
            .and_then(Value::as_u64)
            .is_some_and(|m| len > m)
        {
            return Err(format!("{path}: len {len} > maxItems"));
        }
        if let Some(items) = obj.get("items") {
            for (i, item) in arr.iter().enumerate() {
                validate_instance(root, items, item, &format!("{path}[{i}]"))?;
            }
        }
    }
    if let Some(map) = instance.as_object() {
        if let Some(req) = obj.get("required").and_then(Value::as_array) {
            for k in req.iter().filter_map(Value::as_str) {
                if !map.contains_key(k) {
                    return Err(format!("{path}: missing required key '{k}'"));
                }
            }
        }
        let props = obj.get("properties").and_then(Value::as_object);
        let ap = obj.get("additionalProperties");
        for (k, v) in map {
            let child = if path.is_empty() {
                k.clone()
            } else {
                format!("{path}.{k}")
            };
            if let Some(ps) = props.and_then(|p| p.get(k)) {
                validate_instance(root, ps, v, &child)?;
            } else if let Some(ap_val) = ap {
                match ap_val {
                    Value::Bool(false) => return Err(format!("{path}: unknown property '{k}'")),
                    Value::Bool(true) => {}
                    Value::Object(_) => validate_instance(root, ap_val, v, &child)?,
                    _ => panic!("invalid additionalProperties"),
                }
            }
        }
    }
    if let Some(not_s) = obj.get("not") {
        if validate_instance(root, not_s, instance, path).is_ok() {
            return Err(format!("{path}: unexpectedly matched `not`"));
        }
    }
    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array) {
        if !any_of
            .iter()
            .any(|s| validate_instance(root, s, instance, path).is_ok())
        {
            return Err(format!("{path}: no `anyOf` branch matched {instance}"));
        }
    }
    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array) {
        let count = one_of
            .iter()
            .filter(|s| validate_instance(root, s, instance, path).is_ok())
            .count();
        if count != 1 {
            return Err(format!("{path}: expected 1 `oneOf` match, got {count}"));
        }
    }
    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for s in all_of {
            validate_instance(root, s, instance, path)?;
        }
    }
    if let Some(if_s) = obj.get("if") {
        if validate_instance(root, if_s, instance, path).is_ok() {
            if let Some(then_s) = obj.get("then") {
                validate_instance(root, then_s, instance, path)?;
            }
        } else if let Some(else_s) = obj.get("else") {
            validate_instance(root, else_s, instance, path)?;
        }
    }
    Ok(())
}

fn validate_toml(schema: &Value, toml_src: &str) -> Result<(), String> {
    let val: toml::Value = toml::from_str(toml_src).map_err(|e| e.to_string())?;
    validate_instance(schema, schema, &toml_to_json(&val), "")
}

fn load_schema() -> Value {
    serde_json::from_str(&fs::read_to_string(schema_path()).expect("read schema"))
        .expect("parse schema JSON")
}

fn extract_readme_toml_blocks() -> Vec<String> {
    let readme = fs::read_to_string(repo_root().join("README.md")).expect("read README.md");
    let mut blocks = Vec::new();
    let mut rest = readme.as_str();
    while let Some(start) = rest.find("```toml") {
        let after = &rest[start + 7..];
        let Some(nl) = after.find('\n') else { break };
        let body = &after[nl + 1..];
        let Some(end) = body.find("```") else { break };
        blocks.push(body[..end].to_string());
        rest = &body[end + 3..];
    }
    blocks
}

#[test]
fn config_schema_matches_generated() {
    let generated = format_schema(&generate_schema());
    let on_disk = fs::read_to_string(schema_path()).expect("read config.schema.json");
    assert_eq!(
        on_disk.replace("\r\n", "\n"),
        generated,
        "config.schema.json is out of date; regenerate with:\n  \
         cargo test -p leopardwm-daemon --bin leopardwm config::config_schema::regenerate_config_schema -- --ignored --exact"
    );
}

#[test]
#[ignore = "explicitly rewrites config.schema.json"]
fn regenerate_config_schema() {
    fs::write(schema_path(), format_schema(&generate_schema())).expect("write config.schema.json");
}

#[test]
fn config_schema_accepts_default_and_documented_examples() {
    let schema = load_schema();
    let mut default_json = serde_json::to_value(Config::default()).expect("serialize default");
    if let Value::Object(ref mut m) = default_json {
        strip_null_fields(m);
    }
    validate_instance(&schema, &schema, &default_json, "").expect("default config must pass");

    let template = leopardwm_ipc::config_template::render_default_config();
    validate_toml(&schema, &template).expect("default template must pass");
    assert!(!template.contains("#:schema"));

    let blocks = extract_readme_toml_blocks();
    assert!(!blocks.is_empty());
    for (idx, block) in blocks.iter().enumerate() {
        let trimmed = block.trim();
        let comment_only = trimmed
            .lines()
            .all(|l| l.trim().is_empty() || l.trim().starts_with('#'));
        let candidate = if trimmed.starts_with('[') || comment_only {
            block.clone()
        } else {
            format!("[gestures]\n{block}")
        };
        validate_toml(&schema, &candidate)
            .unwrap_or_else(|e| panic!("README TOML block #{idx} failed: {e}\n{candidate}"));
    }
}

#[test]
fn config_schema_matches_runtime_rules() {
    let schema = load_schema();

    // Every accepted legacy/custom form must pass both schema and real Config::parse().
    let valid_cases = [
        "[layout]\ncenter_single_column = true\nouter_gap = 12\ndefault_column_width = 800\nmin_column_width = 300\nmax_column_width = 1600\n",
        "[behavior]\nhide_offscreen_taskbar_buttons = false\nworkspace_edge_wrap = true\n",
        "[behavior]\nworkspace_edge_wrap = false\n",
        "[behavior]\nworkspace_edge_wrap = \"clamp\"\n",
        "[layout]\nwidth_presets = [1, 0.5]\nheight_presets = [1]\n",
        "[layout.rows]\nsplit = \"\"\n",
        "[layout.rows]\nsplit = \",50%, , 50%,\"\n",
        "[layout.rows]\nsplit = [\".5\", \"1.\", \"+1\", \"1e0\"]\n",
        "[layout.rows]\nsplit = \"1.5e-1, 1/2%\"\n",
        "[layout.rows]\nsplit = [1, 2]\n",
        "[[layout.rows.workspaces]]\nworkspace = 3\nsplit = [\"1/3\", \"1/3\", \"1/3\"]\n",
        "[[layout.rows.workspaces]]\nworkspaces = \"\"\nsplit = [\"100%\"]\n",
        "[[layout.rows.workspaces]]\nworkspaces = \",01, +2, 03-+05,\"\nsplit = [\"100%\"]\n",
        "[hotkeys]\n\"Ctrl+Alt+X\" = \"panic-revert\"\n\"Ctrl+Alt+Q\" = \"width_third\"\ndisabled = [\"close-window\", \"Resize-Grow\"]\n",
        "[gestures]\nswipe_left = \"\"\nswipe_right = \"Focus-Left\"\nscroll_up = \"resize-shrink\"\n",
        "[[window_rules]]\ncolumn_width = 1\n",
    ];
    for case in valid_cases {
        validate_toml(&schema, case).unwrap_or_else(|e| panic!("rejected valid case: {e}\n{case}"));
        let mut cfg = Config::parse(case).unwrap_or_else(|e| panic!("parse failed: {e}\n{case}"));
        let warnings = cfg.validate();
        assert!(
            warnings.is_empty(),
            "unexpected warning:\n{case}\n{warnings:?}"
        );
    }

    // Legacy migrations must take effect in real Config::parse().
    let legacy = Config::parse(
        "[layout]\ncenter_single_column = true\nouter_gap = 12\n[behavior]\nhide_offscreen_taskbar_buttons = false\nworkspace_edge_wrap = true\n[hotkeys]\n\"Ctrl+Alt+Q\" = \"width_third\"\n\"Ctrl+Alt+Z\" = \"WIDTH_THIRD\"\n",
    )
    .expect("parse legacy");
    assert_eq!(
        legacy.layout.center_columns.center_columns,
        CenterColumnsConfig::Single
    );
    assert_eq!(
        (
            legacy.layout.outer_gap_left,
            legacy.layout.outer_gap_right,
            legacy.layout.outer_gap_top,
            legacy.layout.outer_gap_bottom
        ),
        (12, 12, 12, 12)
    );
    assert_eq!(
        legacy.behavior.taskbar_buttons,
        super::TaskbarButtons::ShowAll
    );
    assert_eq!(
        legacy.behavior.workspace_edge_wrap,
        super::WorkspaceEdgeWrap::Wrap
    );
    assert!(!legacy.hotkeys.bindings.contains_key("Ctrl+Alt+Q"));
    assert!(legacy.hotkeys.bindings.contains_key("Ctrl+Alt+Z"));

    let rows = Config::parse(
        "[layout.rows]\nsplit = \",50%, , 50%,\"\n[[layout.rows.workspaces]]\nworkspaces = \",01, +2, 03-+05,\"\nsplit = \"\"\n",
    )
    .expect("parse custom rows");
    assert_eq!(rows.layout.rows.split, vec!["50%", "50%"]);
    assert_eq!(
        rows.layout.rows.workspaces[0].workspaces,
        vec![1, 2, 3, 4, 5]
    );
    assert_eq!(rows.layout.rows.workspaces[0].split, vec!["100%"]);

    // Exhaustive check of non-derived fixed values against both schema and real validation.
    for level in LOG_LEVELS {
        for v in [*level, &level.to_ascii_uppercase()] {
            assert_schema_and_validate(
                &schema,
                &format!("[behavior]\nlog_level = \"{v}\"\n"),
                "behavior.log_level",
                true,
            );
        }
    }
    for m in focus_lock_modifiers() {
        for v in [m.as_str(), &m.to_ascii_lowercase()] {
            assert_schema_and_validate(
                &schema,
                &format!("[behavior]\nfocus_lock_modifier = \"{v}\"\n"),
                "behavior.focus_lock_modifier",
                true,
            );
        }
    }
    let combined = DRAG_MODIFIER_NAMES.join(" + ");
    for value in DRAG_MODIFIER_NAMES
        .iter()
        .copied()
        .chain([combined.as_str(), "none", "", " "])
    {
        for v in [value, &value.to_ascii_uppercase()] {
            assert_schema_and_validate(
                &schema,
                &format!("[behavior]\ndrag_modifier = \"{v}\"\n"),
                "behavior.drag_modifier",
                true,
            );
        }
    }
    for value in [
        "F1", "F13", "Win+F24", "Win+none", "Ctrl+", "+Win", "LMenu", "Win+H",
    ] {
        assert_schema_and_validate(
            &schema,
            &format!("[behavior]\ndrag_modifier = \"{value}\"\n"),
            "behavior.drag_modifier",
            false,
        );
    }
    for loc in supported_locales() {
        assert_schema_and_validate(
            &schema,
            &format!("[appearance]\nlanguage = \"{loc}\"\n"),
            "appearance.language",
            true,
        );
    }
    for pos in BORDER_POSITIONS {
        assert_schema_and_validate(
            &schema,
            &format!("[appearance]\nactive_border_position = \"{pos}\"\n"),
            "appearance.active_border_position",
            true,
        );
    }
    for easing in serde_enum_variants::<leopardwm_core_layout::Easing>() {
        assert_schema_and_validate(
            &schema,
            &format!("[animation]\neasing = \"{easing}\"\n"),
            "animation.easing",
            true,
        );
    }

    // Rejected unknown keys, bad enums, deprecated placement, and invalid custom forms.
    for case in [
        "[nonexistent]\nfoo = 1\n",
        "[layout]\nunknown_key = true\n",
        "[layout.rows]\nunknown_row_key = 1\n",
        "[[window_rules]]\nunknown_rule_key = 1\n",
        "[layout]\ncentering_mode = \"bogus\"\n",
        "[animation]\neasing = \"bounce\"\n",
        "[appearance]\nactive_border_position = \"middle\"\n",
        "[behavior]\nworkspace_edge_wrap = \"invalid\"\n",
        "[behavior]\ntaskbar_buttons = \"invalid\"\n",
        "[hotkeys]\n\"Ctrl+Alt+H\" = \"not_a_real_action\"\n",
        "[hotkeys]\n\"Ctrl+Alt+H\" = \"width-third\"\n",
        "[hotkeys]\n\"Ctrl+Alt+H\" = \"WIDTH_THIRD\"\n",
        "[hotkeys]\ndisabled = [\"width_third\"]\n",
        "[hotkeys]\ndisabled = [\"not_a_real_action\"]\n",
        "[gestures]\nswipe_left = \"width_third\"\n",
        "[gestures]\nswipe_left = \"not_a_real_action\"\n",
        "[[layout.rows.workspaces]]\nworkspace = 0\n",
        "[[layout.rows.workspaces]]\nworkspaces = \"0, 2\"\n",
        "[layout.rows]\nsplit = [\"20%\", \"20%\", \"20%\", \"20%\", \"20%\"]\n",
        "[layout.rows]\nsplit = [0, 1]\n",
        "[layout.rows]\nsplit = []\n",
    ] {
        assert!(
            validate_toml(&schema, case).is_err(),
            "expected rejection:\n{case}"
        );
    }

    assert_bounds_agree(&schema);
}

fn assert_schema_and_validate(schema: &Value, toml_src: &str, field: &str, valid: bool) {
    assert_eq!(
        validate_toml(schema, toml_src).is_ok(),
        valid,
        "schema mismatch:\n{toml_src}"
    );
    let mut cfg: Config = toml::from_str(toml_src).expect("parse fixture");
    let warnings = cfg.validate();
    assert_eq!(
        !warnings.iter().any(|w| w.field == field),
        valid,
        "validate() mismatch on {field}:\n{toml_src}\nwarnings={warnings:?}"
    );
}

fn assert_bounds_agree(schema: &Value) {
    // Data-driven both-sides checks for every Config::validate() numeric bound.
    let gap_max = MAX_LAYOUT_GAP as i64;
    let anim_max = MAX_ANIMATION_DURATION_MS as i64;
    let ranges: &[(&str, &str, i64, i64)] = &[
        ("layout", "gap", 0, gap_max),
        ("layout", "outer_gap_left", 0, gap_max),
        ("layout", "outer_gap_right", 0, gap_max),
        ("layout", "outer_gap_top", 0, gap_max),
        ("layout", "outer_gap_bottom", 0, gap_max),
        ("layout.rows", "gap", 0, gap_max),
        ("behavior", "move_step", 1, 1000),
        ("appearance", "tab_strip_height", 16, 64),
        ("animation", "layout_duration_ms", 0, anim_max),
        ("animation", "workspace_switch_duration_ms", 0, anim_max),
        ("animation", "scroll_duration_ms", 0, anim_max),
        ("animation", "overview_duration_ms", 0, anim_max),
        (
            "gestures",
            "diagnostic_capture_secs",
            0,
            MAX_DIAGNOSTIC_CAPTURE_SECS as i64,
        ),
    ];
    for &(sec, key, min, max) in ranges {
        let field = format!("{sec}.{key}");
        assert_schema_and_validate(schema, &format!("[{sec}]\n{key} = {min}\n"), &field, true);
        assert_schema_and_validate(schema, &format!("[{sec}]\n{key} = {max}\n"), &field, true);
        if min > 0 || sec.starts_with("layout") {
            assert_schema_and_validate(
                schema,
                &format!("[{sec}]\n{key} = {}\n", min - 1),
                &field,
                false,
            );
        }
        assert_schema_and_validate(
            schema,
            &format!("[{sec}]\n{key} = {}\n", max + 1),
            &field,
            false,
        );
    }

    for (src, field, valid) in [
        (
            "[layout]\nwidth_presets = []\n",
            "layout.width_presets",
            false,
        ),
        (
            "[layout]\nheight_presets = []\n",
            "layout.height_presets",
            false,
        ),
        (
            "[layout]\ndefault_width_preset = 0\n",
            "layout.default_width_preset",
            false,
        ),
        (
            "[layout]\nsecondary_default_width_preset = 0\n",
            "layout.secondary_default_width_preset",
            false,
        ),
        (
            "[behavior]\nfocus_follows_mouse = false\nfocus_follows_mouse_delay_ms = 49\n",
            "behavior.focus_follows_mouse_delay_ms",
            true,
        ),
        (
            "[behavior]\nfocus_follows_mouse = true\nfocus_follows_mouse_delay_ms = 49\n",
            "behavior.focus_follows_mouse_delay_ms",
            false,
        ),
        (
            "[behavior]\nfocus_follows_mouse = true\nfocus_follows_mouse_delay_ms = 50\n",
            "behavior.focus_follows_mouse_delay_ms",
            true,
        ),
        (
            "[snap_hints]\nenabled = false\nduration_ms = 49\n",
            "snap_hints.duration_ms",
            true,
        ),
        (
            "[snap_hints]\nenabled = true\nduration_ms = 49\n",
            "snap_hints.duration_ms",
            false,
        ),
        (
            "[snap_hints]\nduration_ms = 49\n",
            "snap_hints.duration_ms",
            false,
        ),
        (
            "[snap_hints]\nenabled = true\nduration_ms = 50\n",
            "snap_hints.duration_ms",
            true,
        ),
        (
            "[appearance]\nlanguage = \"xx-YY\"\n",
            "appearance.language",
            false,
        ),
        (
            "[behavior]\nlog_level = \"verbose\"\n",
            "behavior.log_level",
            false,
        ),
        (
            "[behavior]\nfocus_lock_modifier = \"F1\"\n",
            "behavior.focus_lock_modifier",
            false,
        ),
        ("[[window_rules]]\nrow = 0\n", "window_rules[0].row", false),
        ("[[window_rules]]\nrow = 1\n", "window_rules[0].row", true),
        ("[[window_rules]]\nrow = 4\n", "window_rules[0].row", true),
        ("[[window_rules]]\nrow = 5\n", "window_rules[0].row", false),
        (
            "[[window_rules]]\naction = \"float\"\nrow = 2\n",
            "window_rules[0].row",
            false,
        ),
    ] {
        assert_schema_and_validate(schema, src, field, valid);
    }

    for (sec, key) in [
        ("appearance", "active_border_color"),
        ("appearance", "tab_strip_bg"),
        ("appearance", "tab_strip_active_bg"),
        ("appearance", "tab_strip_active_text"),
        ("appearance", "tab_strip_inactive_text"),
    ] {
        let field = format!("{sec}.{key}");
        assert_schema_and_validate(
            schema,
            &format!("[{sec}]\n{key} = \"4285F4\"\n"),
            &field,
            true,
        );
        assert_schema_and_validate(
            schema,
            &format!("[{sec}]\n{key} = \"4285F\"\n"),
            &field,
            false,
        );
    }
    assert_schema_and_validate(
        schema,
        "[[window_rules]]\nborder_color = \"4285F\"\n",
        "window_rules[0].border_color",
        false,
    );

    // compile_window_rules() bounds.
    for (src, valid, field) in [
        (
            "[[window_rules]]\nmatch_max_width = 0\n",
            false,
            "match_max_width",
        ),
        (
            "[[window_rules]]\nmatch_max_width = 1\n",
            true,
            "match_max_width",
        ),
        (
            "[[window_rules]]\nmatch_max_height = 0\n",
            false,
            "match_max_height",
        ),
        (
            "[[window_rules]]\nmatch_max_height = 1\n",
            true,
            "match_max_height",
        ),
        (
            "[[window_rules]]\nopen_on_workspace = 0\n",
            false,
            "open_on_workspace",
        ),
        (
            "[[window_rules]]\nopen_on_workspace = 1\n",
            true,
            "open_on_workspace",
        ),
        (
            "[[window_rules]]\nopen_on_workspace = 9\n",
            true,
            "open_on_workspace",
        ),
        (
            "[[window_rules]]\nopen_on_workspace = 10\n",
            false,
            "open_on_workspace",
        ),
        (
            "[[window_rules]]\nopen_in_column = 0\n",
            false,
            "open_in_column",
        ),
        (
            "[[window_rules]]\nopen_in_column = 1\n",
            true,
            "open_in_column",
        ),
        (
            "[[window_rules]]\ncolumn_width = 0.049\n",
            false,
            "column_width",
        ),
        (
            "[[window_rules]]\ncolumn_width = 0.05\n",
            true,
            "column_width",
        ),
        (
            "[[window_rules]]\ncolumn_width = 1.0\n",
            true,
            "column_width",
        ),
        (
            "[[window_rules]]\ncolumn_width = 1.01\n",
            false,
            "column_width",
        ),
    ] {
        assert_eq!(validate_toml(schema, src).is_ok(), valid, "schema:\n{src}");
        let r = &toml::from_str::<Config>(src)
            .expect("parse")
            .compile_window_rules()[0];
        let kept = match field {
            "match_max_width" => r.match_max_width.is_some(),
            "match_max_height" => r.match_max_height.is_some(),
            "open_on_workspace" => r.open_on_workspace.is_some(),
            "open_in_column" => r.open_in_column.is_some(),
            "column_width" => r.column_width.is_some(),
            _ => unreachable!(),
        };
        assert_eq!(kept, valid, "compile_window_rules() on {field}:\n{src}");
    }
}
