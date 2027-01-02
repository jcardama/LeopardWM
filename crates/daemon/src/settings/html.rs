pub const SETTINGS_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title data-i18n="settings.text.leopardwm_settings"></title>
<style>
/* ── Reset ────────────────────────────────────────────────────────── */
*, *::before, *::after { box-sizing: border-box; margin: 0; padding: 0; }

/* ── WinUI 3 Design Tokens ────────────────────────────────────────── */
:root {
  --font: 'Segoe UI Variable', 'Segoe UI', system-ui, sans-serif;
  --nav-w: 200px;
  --ctrl-radius: 4px;
  --overlay-radius: 8px;

  /* Light Theme */
  --bg: #f3f3f3;
  --bg-secondary: #eeeeee;
  --bg-tertiary: #f9f9f9;
  --bg-solid-quaternary: #ffffff;

  --card-bg: rgba(255,255,255,0.70);
  --card-bg-secondary: rgba(246,246,246,0.50);
  --card-stroke: rgba(0,0,0,0.06);

  --text-primary: rgba(0,0,0,0.89);
  --text-secondary: rgba(0,0,0,0.61);
  --text-tertiary: rgba(0,0,0,0.45);

  --ctrl-fill: rgba(255,255,255,0.70);
  --ctrl-fill-secondary: rgba(249,249,249,0.50);
  --ctrl-fill-input-active: #ffffff;
  --ctrl-stroke: rgba(0,0,0,0.06);
  --ctrl-stroke-secondary: rgba(0,0,0,0.16);
  --ctrl-strong-fill: rgba(0,0,0,0.45);
  --ctrl-strong-fill-disabled: rgba(0,0,0,0.32);

  --subtle-secondary: rgba(0,0,0,0.04);
  --subtle-tertiary: rgba(0,0,0,0.02);
  --divider-stroke: rgba(0,0,0,0.06);

  --accent: #005a9e;
  --accent-secondary: rgba(0,90,158,0.90);
  --accent-tertiary: rgba(0,90,158,0.80);
  --accent-text: #ffffff;
  --danger: #c42b1c;

  --infobar-stroke: rgba(0,0,0,0.0578); /* CardStrokeColorDefault */
  --info-bg: rgba(0, 120, 212, 0.06);
  --info-stroke: #0078d4;
  --success-bg: rgba(16, 124, 16, 0.06);
  --success-stroke: #107c10;
  --warning-bg: #FFF4CE;          /* SystemFillColorCautionBackground */
  --warning-stroke: #9D5D00;      /* SystemFillColorCaution */
  --error-bg: rgba(200, 43, 28, 0.06);
  --error-stroke: var(--danger);

  --toggle-off-stroke: rgba(0,0,0,0.45);
  --toggle-off-thumb: rgba(0,0,0,0.61);
  --toggle-on-thumb: #ffffff;

  --scrollbar-thumb: rgba(0,0,0,0.37);
  --shadow: 0 2px 8px rgba(0,0,0,0.12), 0 0 1px rgba(0,0,0,0.08);
}

@media (prefers-color-scheme: dark) {
  :root {
    --bg: #202020;
    --bg-secondary: #1c1c1c;
    --bg-tertiary: #282828;
    --bg-solid-quaternary: #2c2c2c;

    --card-bg: rgba(255,255,255,0.05);
    --card-bg-secondary: rgba(255,255,255,0.03);
    --card-stroke: rgba(0,0,0,0.10);

    --text-primary: #ffffff;
    --text-secondary: rgba(255,255,255,0.77);
    --text-tertiary: rgba(255,255,255,0.53);

    --ctrl-fill: rgba(255,255,255,0.06);
    --ctrl-fill-secondary: rgba(255,255,255,0.08);
    --ctrl-fill-input-active: rgba(30,30,30,0.70);
    --ctrl-stroke: rgba(255,255,255,0.07);
    --ctrl-stroke-secondary: rgba(255,255,255,0.09);
    --ctrl-strong-fill: rgba(255,255,255,0.54);
    --ctrl-strong-fill-disabled: rgba(255,255,255,0.25);

    --subtle-secondary: rgba(255,255,255,0.06);
    --subtle-tertiary: rgba(255,255,255,0.04);
    --divider-stroke: rgba(0,0,0,0.30);

    --accent: #76b9ed;
    --accent-secondary: rgba(118,185,237,0.90);
    --accent-tertiary: rgba(118,185,237,0.80);
    --accent-text: #003046;
    --danger: #ff99a4;

    --infobar-stroke: rgba(255,255,255,0.0837); /* CardStrokeColorDefault (dark) */
    --info-bg: rgba(118, 185, 237, 0.10);
    --success-bg: rgba(109, 202, 70, 0.10);
    --success-stroke: #6ccb5f;
    --warning-bg: #433519;          /* SystemFillColorCautionBackground (dark) */
    --warning-stroke: #FCE100;      /* SystemFillColorCaution (dark) */
    --error-bg: rgba(255, 153, 164, 0.08);

    --toggle-off-stroke: rgba(255,255,255,0.54);
    --toggle-off-thumb: rgba(255,255,255,0.77);
    --toggle-on-thumb: #1a1a1a;

    --scrollbar-thumb: rgba(255,255,255,0.37);
    --shadow: 0 2px 8px rgba(0,0,0,0.36), 0 0 1px rgba(0,0,0,0.24);
  }
}

/* ── High Contrast / Forced Colors ─────────────────────────────────── */
@media (forced-colors: active) {
  html, body {
    background: Canvas !important;
    color: CanvasText !important;
  }
  .sidebar {
    background: Canvas !important;
    border-color: CanvasText !important;
  }
  .nav-item {
    color: CanvasText !important;
    background: transparent !important;
    forced-color-adjust: none;
  }
  .nav-item:hover, .nav-item.active {
    background: Highlight !important;
    color: HighlightText !important;
  }
  .nav-item.active::before {
    background: HighlightText !important;
  }
  .nav-item .nav-icon {
    stroke: currentColor !important;
  }
  .section-title {
    color: CanvasText !important;
  }
  .card {
    background: Canvas !important;
    border-color: CanvasText !important;
  }
  .field + .field {
    border-color: GrayText !important;
  }
  .field-label, .field-desc {
    color: CanvasText !important;
  }
  input, textarea, select, button, .combobox-trigger {
    background: ButtonFace !important;
    color: ButtonText !important;
    border-color: ButtonBorder !important;
  }
  .btn-accent:enabled {
    forced-color-adjust: none;
    background: Highlight !important;
    color: HighlightText !important;
    border-color: Highlight !important;
  }
  .btn-accent:enabled:hover { border-color: HighlightText !important; }
  .btn-accent:disabled { color: GrayText !important; border-color: GrayText !important; }
  .info-bar {
    background: Canvas !important;
    border-color: Highlight !important;
  }
  .info-bar-icon { fill: CanvasText !important; }
  .info-bar-title, .info-bar-message { color: CanvasText !important; }
  .combobox-popup {
    background: Canvas !important;
    border-color: CanvasText !important;
  }
  .combobox-option {
    forced-color-adjust: none;
    color: CanvasText !important;
    background: transparent !important;
  }
  .combobox-option:hover, .combobox-option.selected {
    background: Highlight !important;
    color: HighlightText !important;
  }
}

/* ── Typography ───────────────────────────────────────────────────── */
html, body {
  height: 100%; width: 100%;
  font-family: var(--font);
  font-size: 14px;
  line-height: 20px;
  color: var(--text-primary);
  background: transparent;
  overflow: hidden;
  -webkit-user-select: none;
  user-select: none;
}

/* ── App Shell ────────────────────────────────────────────────────── */
.app { display: flex; height: 100%; }

/* ── NavigationView ───────────────────────────────────────────────── */
.nav {
  width: var(--nav-w);
  min-width: var(--nav-w);
  padding: 12px 4px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.nav-brand {
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  padding: 8px 16px;
}

.nav-item {
  display: flex;
  align-items: center;
  gap: 12px;
  height: 36px;
  padding: 0 12px;
  margin: 0 4px;
  border-radius: var(--ctrl-radius);
  color: var(--text-primary);
  text-decoration: none;
  font-size: 14px;
  line-height: 20px;
  cursor: pointer;
  background: transparent;
  border: none;
  width: calc(100% - 8px);
  transition: background 0.08s;
  position: relative;
}
.nav-item:hover { background: var(--subtle-secondary); }
.nav-item:active { background: var(--subtle-tertiary); }
.nav-item.active {
  background: var(--subtle-secondary);
  font-weight: 600;
}
.nav-item.active::before {
  content: '';
  position: absolute;
  left: 0;
  top: 50%;
  transform: translateY(-50%);
  width: 3px;
  height: 16px;
  background: var(--accent);
  border-radius: 2px;
}

.nav-spacer { flex: 1; }

.nav-icon {
  width: 16px;
  height: 16px;
  flex-shrink: 0;
  stroke: currentColor;
  fill: none;
  stroke-width: 1.2;
  stroke-linecap: round;
  stroke-linejoin: round;
}

/* ── Settings search ──────────────────────────────────────────────── */
.nav-search { position: relative; margin: 4px 4px 12px; }
.nav-search .input-wrap { display: block; }
.nav-search input[type="text"] { width: 100%; height: 32px; padding-right: 36px; text-overflow: ellipsis; }
.nav-search input::placeholder { color: var(--text-secondary); opacity: 1; }
.nav-search.has-text input[type="text"]:focus { padding-right: 68px; }
.nav-search-icon, .nav-search-clear { position: absolute; display: flex; align-items: center; justify-content: center; color: var(--text-secondary); }
.nav-search-icon { top: 2px; right: 4px; width: 32px; height: 28px; pointer-events: none; }
.nav-search-clear { display: none; top: 4px; right: 38px; width: 28px; height: 24px; padding: 0; border: 0; background: transparent; border-radius: var(--ctrl-radius); }
.nav-search.has-text:focus-within .nav-search-clear { display: flex; }
.nav-search-clear:hover { background: var(--subtle-secondary); }
.nav-search-glyph { width: 12px; height: 12px; fill: none; stroke: currentColor; stroke-width: 1.1; stroke-linecap: round; }
/* Never display:none, so the status line exists for screen readers before it is filled. */
.nav-search-popup { position: fixed; z-index: 10000; width: 320px; overflow-y: auto; }
.nav-search.open .nav-search-popup { padding: 2px 0; background: var(--bg-solid-quaternary); border: 1px solid var(--card-stroke); border-radius: var(--overlay-radius); box-shadow: var(--shadow); }
.nav-search-option { position: relative; display: flex; gap: 12px; align-items: flex-start; min-height: 40px; margin: 2px 4px; padding: 6px 12px; border-radius: var(--ctrl-radius); cursor: pointer; }
.nav-search-option .nav-icon { margin-top: 2px; }
.nav-search-option:hover, .nav-search-option.current { background: var(--subtle-secondary); }
.nav-search-option.current::before { content: ''; position: absolute; left: 0; top: 50%; transform: translateY(-50%); width: 3px; height: 16px; border-radius: 1.5px; background: var(--accent); }
.nav-search-text { min-width: 0; flex: 1; }
.nav-search-name { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.nav-search-meta { display: flex; align-items: flex-start; gap: 8px; }
.nav-search-page { flex-shrink: 0; font-size: 12px; line-height: 16px; color: var(--text-secondary); }
.nav-search-keys { display: flex; flex-wrap: wrap; gap: 2px 10px; }
.nav-search-empty:not(:empty) { padding: 10px 16px; color: var(--text-secondary); }
/* Breaks between caps only when the combination alone is wider than the line. */
.key-combo { display: inline-flex; flex-wrap: wrap; gap: 2px 3px; }
/* The uneven padding and margin keep brackets and descenders off the border and centre the caps on the page name's capitals. */
.key-cap { display: inline-flex; align-items: center; justify-content: center; min-width: 14px; height: 14px; margin-top: 2px; padding: 0 3px 2px; font-size: 10px; line-height: 12px; color: var(--text-secondary); background: var(--ctrl-fill); border: 1px solid var(--ctrl-stroke-secondary); border-radius: 3px; }
@media (forced-colors: active) {
  .nav-search .input-wrap::after { background: Highlight; }
  .nav-search.open .nav-search-popup { background: Canvas !important; border-color: CanvasText !important; }
  .nav-search-option { forced-color-adjust: none; color: CanvasText; }
  .nav-search-option .nav-search-page { color: inherit; }
  .nav-search-option:hover, .nav-search-option.current { background: Highlight; color: HighlightText; }
  .nav-search-option.current::before { background: HighlightText; }
  .key-cap { color: inherit; background: transparent; border-color: currentColor; }
}

/* The row a search result opened. It takes focus, so only the highlight outlines it. */
.field:focus:not(.search-hit), tr:focus:not(.search-hit), .section-title:focus:not(.search-hit), .section-subtitle:focus:not(.search-hit) { outline: none; }
.search-hit { outline: 2px solid var(--accent); outline-offset: -2px; animation: search-hit 2s forwards; }
.section-title.search-hit, .section-subtitle.search-hit { width: fit-content; outline-offset: 2px; }
@keyframes search-hit { 75% { outline-color: var(--accent); } to { outline-color: transparent; } }
@media (prefers-reduced-motion: reduce) { .search-hit { animation: none; } }
@media (forced-colors: active) { .search-hit { outline-color: Highlight; animation: none; } }

/* ── Main ─────────────────────────────────────────────────────────── */
.main { flex: 1; display: flex; flex-direction: column; min-width: 0; }

.content {
  flex: 1;
  overflow-y: auto;
  scrollbar-gutter: stable;
  padding: 12px 2px 12px 12px;
}

/* Scrollbar — thin, transparent track */
.content::-webkit-scrollbar { width: 10px; }
.content::-webkit-scrollbar-track { background: transparent; }
.content::-webkit-scrollbar-thumb {
  background: var(--scrollbar-thumb);
  border-radius: 10px;
  border: 3px solid transparent;
  background-clip: content-box;
  min-height: 30px;
}
.content::-webkit-scrollbar-thumb:hover { border-width: 2px; }


/* ── Sections ─────────────────────────────────────────────────────── */
.section { display: none; }
.section.active { display: block; }
.section-title {
  font-size: 20px;
  font-weight: 600;
  line-height: 28px;
  margin-bottom: 16px;
}
.section-subtitle {
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  margin: 16px 0 4px;
}
.section-desc {
  font-size: 12px;
  line-height: 16px;
  color: var(--text-secondary);
  margin-bottom: 8px;
}

/* ── Card ─────────────────────────────────────────────────────────── */
.card {
  background: var(--card-bg);
  border: 1px solid var(--card-stroke);
  border-radius: var(--overlay-radius);
  padding: 2px 16px;
  margin-bottom: 12px;
}
#default-width-preset-card { margin-top: 12px; }

/* ── Settings Row ─────────────────────────────────────────────────── */
.field {
  display: flex;
  align-items: center;
  justify-content: space-between;
  min-height: 48px;
  padding: 10px 0;
  margin: 0 -16px;
  padding-left: 16px;
  padding-right: 16px;
}
.field + .field { border-top: 1px solid var(--divider-stroke); }
/* Section divider — used to split a card into sub-sections (e.g. the
   border-vs-tab-strip split inside the Appearance card). Mirrors the
   .field + .field hairline so the visual break reads consistently with
   the rest of the card's inter-field dividers. Without this rule the
   <div class="card-divider"> renders as a zero-height empty element
   and adjacent fields look fused into one row. */
.card-divider { height: 0; border-top: 1px solid var(--divider-stroke); margin: 0 -16px; }
.field-info { flex: 1; min-width: 0; padding-right: 16px; }
.field-label { font-size: 14px; line-height: 20px; }
.field-desc { font-size: 12px; line-height: 16px; color: var(--text-secondary); margin-top: 2px; }

/* ── Input Wrapper (for ::after accent line) ─────────────────────── */
.input-wrap {
  position: relative;
  display: inline-block;
  border-radius: var(--ctrl-radius);
  overflow: hidden;
}
.input-wrap::after {
  content: '';
  position: absolute;
  left: 0; right: 0; bottom: 0;
  height: 2px;
  background: var(--accent);
  transform: scaleX(0);
  transition: transform 0.15s cubic-bezier(0.85, 0, 0.15, 1);
}
.input-wrap:focus-within::after { transform: scaleX(1); }

/* ── Hotkey recorder field ───────────────────────────────────────── */
#sec-hotkeys table { table-layout: fixed; }
#sec-hotkeys th:first-child { width: 50%; padding-left: 16px; }
#hotkeys-body > tr:not(.hk-group) > td { background: var(--card-bg-secondary); }
#sec-hotkeys .hk-group td { padding: 0 !important; background: var(--card-bg); }
#sec-hotkeys .hk-group button { display: flex; align-items: center; gap: 20px; width: 100%; min-height: 37px; padding: 2px 8px 2px 16px; border: 0; background: transparent; color: var(--text-primary); font: inherit; font-size: 14px; font-weight: 600; line-height: 20px; text-align: left; cursor: pointer; }
#sec-hotkeys .hk-group button:hover { background: var(--subtle-secondary); }
#sec-hotkeys .hk-group button:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
#sec-hotkeys .hk-group button .combobox-chevron { order: 1; margin-left: auto; box-sizing: border-box; width: 32px; height: 32px; padding: 10px; fill: var(--text-primary); }
#sec-hotkeys .hk-group button[aria-expanded="false"] .combobox-chevron { transform: rotate(-90deg); }
#hotkeys-body .hk-cmd-label { padding-left: 32px !important; }
.hk-record { cursor: pointer; }
.hk-record.recording { box-shadow: inset 0 0 0 1px var(--accent); }
.hk-cmd-label[title] { cursor: help; }
.hk-dup-note { display: block; margin-top: 4px; font-size: 11px; line-height: 14px; color: var(--warning-stroke); }
.hk-dup-note:empty { display: none; }

/* ── Inputs / Selects ─────────────────────────────────────────────── */
input[type="text"],
input[type="number"],
textarea,
select {
  font-family: var(--font);
  font-size: 14px;
  line-height: 20px;
  color: var(--text-primary);
  background: var(--ctrl-fill);
  border: 1px solid var(--ctrl-stroke);
  border-bottom: 1px solid var(--ctrl-stroke-secondary);
  border-radius: var(--ctrl-radius);
  padding: 5px 11px 6px;
  min-height: 32px;
  outline: none;
  transition: background 0.08s, border-color 0.08s;
}
input[type="text"]:hover,
input[type="number"]:hover,
textarea:hover,
select:hover {
  background: var(--ctrl-fill-secondary);
}
input[type="text"]:focus,
input[type="number"]:focus,
textarea:focus,
select:focus {
  background: var(--ctrl-fill-input-active);
  border-color: var(--ctrl-stroke);
  border-bottom-color: transparent;
}
input[type="number"] { width: 100px; }
input[type="text"] { width: 180px; }

/* Hide native number spinners */
input[type="number"]::-webkit-inner-spin-button,
input[type="number"]::-webkit-outer-spin-button {
  -webkit-appearance: none;
  margin: 0;
}

/* ── Color Picker ─────────────────────────────────────────────────── */
input[type="color"] {
  width: 40px; height: 32px;
  border: 1px solid var(--ctrl-stroke);
  border-radius: var(--ctrl-radius);
  padding: 3px;
  cursor: pointer;
  background: var(--ctrl-fill);
  -webkit-appearance: none;
}
input[type="color"]::-webkit-color-swatch-wrapper { padding: 0; }
input[type="color"]::-webkit-color-swatch { border: none; border-radius: 2px; }

/* ── Custom ComboBox ──────────────────────────────────────────────── */
.combobox {
  position: relative;
  display: inline-block;
  min-width: 140px;
}
/* Narrow variant for table cells holding a single digit (rules WS column) */
.combobox.compact { min-width: 52px; }
.combobox.compact .combobox-trigger { padding: 5px 6px 6px 8px; gap: 4px; }
.combobox-trigger {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  font-family: var(--font);
  font-size: 14px;
  line-height: 20px;
  color: var(--text-primary);
  background: var(--ctrl-fill);
  border: 1px solid var(--ctrl-stroke);
  border-bottom: 1px solid var(--ctrl-stroke-secondary);
  border-radius: var(--ctrl-radius);
  padding: 5px 8px 6px 11px;
  min-height: 32px;
  cursor: pointer;
  text-align: left;
  transition: background 0.08s;
}
.combobox-trigger:hover { background: var(--ctrl-fill-secondary); }
.combobox.disabled .combobox-trigger { opacity: 0.5; cursor: default; }
.combobox.disabled .combobox-trigger:hover { background: var(--ctrl-fill); }
.combobox-text { flex: 1; }
.combobox-chevron {
  width: 12px; height: 12px;
  flex-shrink: 0;
  fill: var(--text-secondary);
  transition: transform 0.12s ease;
}
.combobox.open .combobox-chevron { transform: rotate(180deg); }
.combobox-popup {
  display: none;
  position: fixed;
  background: var(--bg-solid-quaternary);
  border: 1px solid var(--card-stroke);
  border-radius: var(--overlay-radius);
  padding: 4px;
  z-index: 10000;
  box-shadow: var(--shadow);
  overflow-y: auto;
}
.combobox-popup::-webkit-scrollbar, .nav-search-popup::-webkit-scrollbar { width: 3px; }
.combobox-popup::-webkit-scrollbar-track, .nav-search-popup::-webkit-scrollbar-track { background: transparent; }
.combobox-popup::-webkit-scrollbar-thumb, .nav-search-popup::-webkit-scrollbar-thumb { background: var(--text-tertiary); border-radius: 3px; }
.combobox-popup::-webkit-scrollbar-thumb:hover, .nav-search-popup::-webkit-scrollbar-thumb:hover { background: var(--text-secondary); }
.combobox.open .combobox-popup { display: block; }
.combobox-option {
  padding: 6px 12px;
  border-radius: var(--ctrl-radius);
  cursor: pointer;
  font-size: 14px;
  line-height: 20px;
  color: var(--text-primary);
  transition: background 0.06s;
  white-space: nowrap;
}
.combobox-option:hover, .combobox-option:focus-visible { background: var(--subtle-secondary); }
.combobox-option:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
@media (forced-colors: active) {
  .combobox-option:focus-visible { outline-color: CanvasText; }
  .combobox-option.selected:focus-visible, .combobox-option:hover:focus-visible {
    outline-color: HighlightText;
    outline-offset: -5px;
  }
  .combobox-option.selected::before { background: HighlightText !important; }
}
.combobox-option.selected {
  background: var(--subtle-secondary);
  font-weight: 600;
  position: relative;
  padding-left: 28px;
}
.combobox-option.selected::before {
  content: '';
  position: absolute;
  left: 12px;
  top: 50%;
  transform: translateY(-50%);
  width: 4px;
  height: 4px;
  border-radius: 2px;
  background: var(--accent);
}

/* ── Per-rule Options popover (rules table) ──────────────────────── */
.rule-opts { position: relative; display: inline-block; min-width: 80px; }
/* Match the inline table combobox trigger: borderless, transparent, hover fill. */
.rule-opts-btn {
  display: inline-flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  max-width: 200px;
  font-family: var(--font);
  font-size: 14px;
  line-height: 20px;
  color: var(--text-primary);
  background: transparent;
  border: none;
  border-radius: var(--ctrl-radius);
  padding: 4px 8px;
  cursor: pointer;
  text-align: left;
  transition: background 0.08s;
}
.rule-opts-btn .rule-opts-summary { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.rule-opts-btn:hover { background: var(--ctrl-fill-secondary); }
.rule-opts.open .rule-opts-btn .combobox-chevron { transform: rotate(180deg); }
/* MenuFlyout-style options menu: radio submenus, checkmark toggle items,
   separators (WinUI MenuFlyout idiom), plus input rows for numeric options. */
.rule-opts-pop {
  display: none;
  position: fixed;
  z-index: 9000;
  min-width: 248px;
  padding: 4px;
  background: var(--bg-solid-quaternary);
  border: 1px solid var(--card-stroke);
  border-radius: var(--overlay-radius);
  box-shadow: var(--shadow);
}
.rule-opts.open .rule-opts-pop { display: block; }
.menu-item {
  display: flex;
  align-items: center;
  gap: 8px;
  min-height: 34px;
  /* Flush left by default; only items that show an indicator (checkable
     toggles, radios) get the left gutter. */
  padding: 0 12px;
  border-radius: var(--ctrl-radius);
  cursor: pointer;
  position: relative;
  font-size: 14px;
  color: var(--text-primary);
  white-space: nowrap;
}
.menu-item:hover { background: var(--subtle-secondary); }
.menu-item .menu-label { flex: 1; }
.menu-item .menu-value { color: var(--text-secondary); }
.menu-arrow { width: 12px; height: 12px; flex-shrink: 0; fill: var(--text-secondary); }
.menu-item.menu-toggle { padding-left: 32px; }
/* Indicators centered in the 32px gutter (~16px from the left edge). */
.menu-item.menu-toggle.checked::before {
  content: '';
  position: absolute;
  left: 11px;
  top: 50%;
  width: 10px;
  height: 5px;
  border-left: 1.5px solid var(--text-primary);
  border-bottom: 1.5px solid var(--text-primary);
  transform: translateY(-70%) rotate(-45deg);
}
.menu-sep { height: 1px; background: var(--divider-stroke); margin: 5px 8px; }
.menu-item.input-row { cursor: default; }
.menu-item.input-row:hover { background: transparent; }
.menu-item.input-row .opt-num {
  width: 56px;
  min-height: 28px;
  padding: 3px 8px;
  text-align: center;
}
input[aria-invalid="true"] { border-color: var(--danger); }
.field-error {
  color: var(--danger);
  font-size: 12px;
  line-height: 16px;
  margin-top: 4px;
}
.rule-column-width-error {
  padding: 0 12px 6px;
  color: var(--danger);
  font-size: 12px;
  line-height: 16px;
}
.menu-sub {
  display: none;
  position: absolute;
  top: -4px;
  right: calc(100% + 3px);
  z-index: 1;
  min-width: 150px;
  padding: 4px;
  background: var(--bg-solid-quaternary);
  border: 1px solid var(--card-stroke);
  border-radius: var(--overlay-radius);
  box-shadow: var(--shadow);
}
.menu-item.subopen > .menu-sub { display: block; }
.menu-item.sub-right > .menu-sub { right: auto; left: calc(100% + 3px); }
.menu-radio {
  display: flex;
  align-items: center;
  min-height: 34px;
  padding: 0 12px 0 32px;
  border-radius: var(--ctrl-radius);
  cursor: pointer;
  position: relative;
  font-size: 14px;
  color: var(--text-primary);
  white-space: nowrap;
}
.menu-radio:hover { background: var(--subtle-secondary); }
.menu-radio.selected::before {
  content: '';
  position: absolute;
  left: 13px;
  top: 50%;
  width: 6px;
  height: 6px;
  margin-top: -3px;
  border-radius: 50%;
  background: var(--accent);
}

/* ── Toggle Switch (40x20, WinUI 3) ──────────────────────────────── */
.toggle {
  position: relative;
  /* inline-block so the fixed size also applies outside flex rows (e.g.
     inside a table cell); flex containers blockify it the same as before */
  display: inline-block;
  vertical-align: middle;
  width: 40px;
  height: 20px;
  cursor: pointer;
  flex-shrink: 0;
}
.toggle input { display: none; }
.toggle .track {
  position: absolute;
  inset: 0;
  border-radius: 10px;
  background: transparent;
  border: 1px solid var(--toggle-off-stroke);
  transition: background 0.12s, border-color 0.12s;
}
.toggle .thumb {
  position: absolute;
  width: 12px;
  height: 12px;
  left: 4px;
  top: 4px;
  background: var(--toggle-off-thumb);
  border-radius: 6px;
  transition: transform 0.15s cubic-bezier(0.85, 0, 0.15, 1),
              width 0.08s, height 0.08s, left 0.08s, top 0.08s,
              background 0.12s;
  pointer-events: none;
}
.toggle:hover .thumb {
  width: 14px; height: 14px;
  left: 3px; top: 3px;
}
.toggle input:checked ~ .track {
  background: var(--accent);
  border-color: var(--accent);
}
.toggle input:checked ~ .thumb {
  background: var(--toggle-on-thumb);
  transform: translateX(20px);
}
.toggle:hover input:checked ~ .thumb {
  width: 14px; height: 14px;
  left: 3px; top: 3px;
}

/* ── Buttons ──────────────────────────────────────────────────────── */
.btn {
  font-family: var(--font);
  font-size: 14px;
  line-height: 20px;
  padding: 5px 11px 6px;
  min-height: 32px;
  border-radius: var(--ctrl-radius);
  border: 1px solid var(--ctrl-stroke);
  border-bottom: 1px solid var(--ctrl-stroke-secondary);
  background: var(--ctrl-fill);
  color: var(--text-primary);
  cursor: pointer;
  transition: background 0.08s;
}
.btn:hover { background: var(--ctrl-fill-secondary); }
.btn:active {
  background: var(--ctrl-fill-secondary);
  color: var(--text-secondary);
  border-bottom-color: var(--ctrl-stroke);
}
.btn-accent {
  background: var(--accent);
  color: var(--accent-text);
  border: 1px solid transparent;
  border-bottom: 1px solid var(--accent-tertiary);
}
.btn-accent:hover { background: var(--accent-secondary); }
.btn-accent:active { background: var(--accent-tertiary); color: var(--accent-text); border-bottom-color: transparent; }
.btn-sm { font-size: 12px; line-height: 16px; padding: 4px 12px; min-height: 24px; }

/* ── Editable Tables ──────────────────────────────────────────────── */
.table-wrap {
  background: var(--card-bg);
  border: 1px solid var(--card-stroke);
  border-radius: var(--overlay-radius);
  overflow: hidden;
}
table { width: 100%; border-collapse: collapse; font-size: 14px; line-height: 20px; }
th {
  background: var(--card-bg-secondary);
  padding: 8px 8px;
  text-align: left;
  font-weight: 600;
  font-size: 12px;
  line-height: 16px;
  color: var(--text-secondary);
  border-bottom: 1px solid var(--divider-stroke);
}
th:first-child { padding-left: 12px; }
th:last-child { padding-right: 12px; }
td {
  padding: 4px 0;
  border-bottom: 1px solid var(--divider-stroke);
  vertical-align: middle;
}
td:first-child { padding-left: 4px; }
.hk-cmd-label { padding-left: 12px !important; color: var(--text-primary); }
td:last-child { padding-right: 4px; }
tr:last-child td { border-bottom: none; }
td input[type="text"] {
  width: 100%; border: none; background: transparent;
  padding: 4px 8px; min-height: unset;
  border-radius: var(--ctrl-radius);
  border-bottom: 1px solid transparent;
  transition: background 0.08s, border-color 0.08s;
}
td input[type="text"]:hover { background: var(--ctrl-fill-secondary); }
td input[type="text"]:focus {
  background: var(--ctrl-fill-input-active);
  border-bottom-color: transparent;
}
td .input-wrap { display: block; }
td .input-wrap::after { height: 2px; }
/* ── Inline ComboBox (for table cells) ────────────────────────────── */
td .combobox { min-width: 80px; }
td .combobox-trigger {
  border: none;
  background: transparent;
  padding: 4px 8px;
  min-height: unset;
  border-radius: var(--ctrl-radius);
  transition: background 0.08s;
}
td .combobox-trigger:hover { background: var(--ctrl-fill-secondary); }
.table-actions { display: flex; gap: 8px; margin-top: 12px; margin-bottom: 4px; }

.row-delete {
  color: var(--text-tertiary);
  cursor: pointer;
  padding: 0;
  border: none;
  background: none;
  border-radius: var(--ctrl-radius);
  display: flex;
  align-items: center;
  justify-content: center;
  width: 28px; height: 28px;
  transition: background 0.08s, color 0.08s;
}
.row-delete:hover { color: var(--danger); background: var(--subtle-secondary); }
.row-delete:disabled { opacity: 0.4; cursor: default; }
.row-delete:disabled:hover { color: var(--text-tertiary); background: none; }
.row-delete svg { width: 12px; height: 12px; stroke: currentColor; fill: none; stroke-width: 1.5; stroke-linecap: round; }

/* ── Slider ───────────────────────────────────────────────────────── */
.slider-group { display: flex; align-items: center; gap: 12px; }
input[type="range"] {
  -webkit-appearance: none;
  width: 140px; height: 4px;
  background: var(--ctrl-strong-fill);
  border-radius: 2px;
  outline: none;
}
input[type="range"]::-webkit-slider-thumb {
  -webkit-appearance: none;
  width: 20px; height: 20px;
  border-radius: 10px;
  background: var(--accent);
  cursor: pointer;
  border: 4px solid var(--bg-solid-quaternary);
  box-shadow: 0 0 0 1px var(--ctrl-stroke-secondary);
}
.slider-val {
  font-size: 12px; line-height: 16px;
  color: var(--text-secondary);
  min-width: 32px; text-align: right;
}

/* ── About ───────────────────────────────────────────────────────── */
.about-card { display: flex; flex-direction: column; gap: 16px; padding: 20px 16px; }
.about-header { display: flex; align-items: center; gap: 16px; }
.about-icon { width: 48px; height: 48px; border-radius: 8px; }
.about-name { font-size: 20px; font-weight: 600; line-height: 28px; }
.about-version { font-size: 13px; color: var(--text-secondary); line-height: 18px; }
.about-desc { font-size: 13px; color: var(--text-secondary); line-height: 20px; }
.about-divider { height: 1px; background: var(--divider-stroke); }
.about-meta { display: flex; flex-direction: column; gap: 8px; }
.about-row { display: flex; justify-content: space-between; align-items: center; font-size: 13px; }
.about-label { color: var(--text-secondary); }
.about-value { color: var(--text-primary); }
.about-link {
  color: var(--accent);
  text-decoration: none;
  cursor: pointer;
}
.about-link:hover { text-decoration: underline; }
.about-coffee {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 8px 16px;
  border-radius: var(--ctrl-radius);
  background: #ffdd00;
  color: #000000;
  font-size: 13px;
  font-weight: 600;
  text-decoration: none;
  cursor: pointer;
  align-self: flex-start;
  transition: opacity 0.1s;
}
.about-coffee:hover { opacity: 0.85; }
.about-legal-title { font-size: 13px; font-weight: 600; margin-bottom: 4px; }
.about-legal-text {
  font-size: 12px; line-height: 18px;
  color: var(--text-secondary);
  -webkit-user-select: text; user-select: text;
}
.about-legal-text code {
  font-family: 'Cascadia Code', 'Consolas', monospace;
  font-size: 11px;
  background: var(--subtle-secondary);
  padding: 1px 4px;
  border-radius: 3px;
}

/* ── InfoBar (WinUI 3 control: uniform border, severity-tinted solid bg,
      icon left, title bold + message inline, optional close X top-right) ── */
.info-bar {
  display: flex;
  align-items: flex-start;
  gap: 12px;
  min-height: 44px;
  padding: 11px 8px 11px 14px;
  border-radius: var(--ctrl-radius);
  border: 1px solid var(--infobar-stroke);
  background: var(--info-bg);
  margin: 8px 0;
}
.info-bar-icon { flex-shrink: 0; width: 20px; height: 20px; margin-top: 1px; fill: var(--info-stroke); }
.info-bar-content { flex: 1; min-width: 0; padding-top: 1px; font-size: 14px; line-height: 20px; }
.info-bar-title { font-weight: 600; color: var(--text-primary); margin-right: 6px; }
.info-bar-message { color: var(--text-primary); }
.info-bar-close {
  flex-shrink: 0; width: 32px; height: 32px; margin-top: -6px;
  border: none; background: transparent; border-radius: var(--ctrl-radius);
  cursor: pointer; color: var(--text-secondary);
  display: flex; align-items: center; justify-content: center; font-size: 12px;
}
.info-bar-close:hover { background: var(--subtle-secondary); }
.info-bar-close:active { background: var(--subtle-tertiary); }
.info-bar[hidden] { display: none; }
.info-bar.success { background: var(--success-bg); }
.info-bar.success .info-bar-icon { fill: var(--success-stroke); }
.info-bar.warning { background: var(--warning-bg); }
.info-bar.warning .info-bar-icon { fill: var(--warning-stroke); }
.info-bar.error  { background: var(--error-bg); }
.info-bar.error .info-bar-icon { fill: var(--error-stroke); }

.field.stacked { flex-direction: column; align-items: stretch; gap: 6px; }
.field.stacked .input-wrap { display: block; width: 100%; }
.field.stacked input[type="text"], .field.stacked textarea { box-sizing: border-box; width: 100%; }
.field.stacked textarea { min-height: 90px; resize: vertical; }
.info-bar-message, #sec-troubleshooting .field-info { overflow-wrap: anywhere; }
#sec-troubleshooting .troubleshooting-actions { display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0; }
#sec-troubleshooting .troubleshooting-hint { color: var(--text-primary); margin-top: 6px; }
</style>
</head>
<body>
<div class="app">
  <nav class="nav">
    <div class="nav-brand" data-i18n="settings.text.settings"></div>
    <div class="nav-search">
      <input type="text" id="nav-search" data-no-config autocomplete="off" spellcheck="false" role="combobox" aria-autocomplete="list" aria-expanded="false" aria-controls="nav-search-list" aria-keyshortcuts="Control+F" placeholder="" data-i18n-placeholder="settings.search.placeholder" aria-label="" data-i18n-aria-label="settings.search.placeholder">
      <button class="nav-search-clear" type="button" tabindex="-1" aria-label="" data-i18n-aria-label="settings.search.clear"><svg class="nav-search-glyph" viewBox="0 0 12 12" aria-hidden="true"><path d="M2 2l8 8M10 2l-8 8"/></svg></button>
      <span class="nav-search-icon"><svg class="nav-search-glyph" viewBox="0 0 12 12" aria-hidden="true"><circle cx="7" cy="5" r="4"/><path d="M4.1 7.9L1 11"/></svg></span>
      <div class="nav-search-popup">
        <div id="nav-search-list" role="listbox" aria-label="" data-i18n-aria-label="settings.search.results"></div>
        <div class="nav-search-empty" role="status"></div>
      </div>
    </div>
    <a href="#" data-section="layout" class="nav-item active">
      <svg class="nav-icon" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="5" height="11" rx="1"/><rect x="9.5" y="2.5" width="5" height="11" rx="1"/></svg>
      <span data-i18n="settings.text.layout"></span>
    </a>
    <a href="#" data-section="appearance" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><circle cx="8" cy="8" r="5.5"/><path d="M8 2.5v11" stroke-dasharray="1.5 2"/></svg>
      <span data-i18n="settings.text.appearance"></span>
    </a>
    <a href="#" data-section="behavior" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><circle cx="8" cy="8" r="2.5"/><path d="M8 1.5v2m0 9v2m-6.5-6.5h2m9 0h2M3.17 3.17l1.42 1.42m6.82 6.82l1.42 1.42M3.17 12.83l1.42-1.42m6.82-6.82l1.42-1.42"/></svg>
      <span data-i18n="settings.text.behavior"></span>
    </a>
    <a href="#" data-section="hotkeys" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><rect x="1" y="3.5" width="14" height="9" rx="1.5"/><rect x="3.5" y="5.5" width="2" height="1.5" rx="0.3"/><rect x="7" y="5.5" width="2" height="1.5" rx="0.3"/><rect x="10.5" y="5.5" width="2" height="1.5" rx="0.3"/><rect x="5" y="9" width="6" height="1.5" rx="0.3"/></svg>
      <span data-i18n="settings.text.hotkeys"></span>
    </a>
    <a href="#" data-section="rules" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><rect x="3" y="1.5" width="10" height="13" rx="1.5"/><line x1="5.5" y1="5" x2="10.5" y2="5"/><line x1="5.5" y1="8" x2="10.5" y2="8"/><line x1="5.5" y1="11" x2="8.5" y2="11"/></svg>
      <span data-i18n="settings.text.rules"></span>
    </a>
    <a href="#" data-section="gestures" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><path d="M8 2v7"/><path d="M5.5 6.5L8 9l2.5-2.5"/><path d="M4 12.5c0-1 1-2 4-2s4 1 4 2" /></svg>
      <span data-i18n="settings.text.gestures"></span>
    </a>
    <a href="#" data-section="snaphints" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16" stroke-width="1.5"><path d="M2 5.5V3.5a1.5 1.5 0 011.5-1.5H5.5"/><path d="M10.5 2H12.5A1.5 1.5 0 0114 3.5V5.5"/><path d="M14 10.5v2a1.5 1.5 0 01-1.5 1.5H10.5"/><path d="M5.5 14H3.5A1.5 1.5 0 012 12.5V10.5"/></svg>
      <span data-i18n="settings.text.snap_hints_titlecase"></span>
    </a>
    <!-- Troubleshooting -->
    <a href="#" data-section="troubleshooting" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><path d="M2 8h3l1.5-4 3 8 1.5-4h3"/></svg>
      <span data-i18n="settings.troubleshooting.title"></span>
    </a>
    <!-- End Troubleshooting -->
    <div class="nav-spacer"></div>
    <a href="#" data-section="report" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><path d="M3 2h10v9H7l-4 3z"/><path d="M8 4v3m0 2v.1"/></svg>
      <span data-i18n="settings.report.title"></span>
    </a>
    <a href="#" data-section="about" class="nav-item">
      <svg class="nav-icon" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6.5" fill="none" stroke-width="1.2"/><text x="8" y="11.5" text-anchor="middle" font-size="9" font-weight="600" fill="currentColor" stroke="none">i</text></svg>
      <span data-i18n="settings.text.about"></span>
    </a>
  </nav>

  <div class="main">
    <div class="content">
      <!-- Layout -->
      <div id="sec-layout" class="section active">
        <h2 class="section-title" data-i18n="settings.text.layout"></h2>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.gap.label"></div><div class="field-desc" data-i18n="settings.layout.gap.description"></div></div>
            <input type="number" id="layout-gap" min="0" max="100">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.outer_gap_left.label"></div><div class="field-desc" data-i18n="settings.layout.outer_gap_left.description"></div></div>
            <input type="number" id="layout-outer_gap_left" min="0" max="100">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.outer_gap_right.label"></div><div class="field-desc" data-i18n="settings.layout.outer_gap_right.description"></div></div>
            <input type="number" id="layout-outer_gap_right" min="0" max="100">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.outer_gap_top.label"></div><div class="field-desc" data-i18n="settings.layout.outer_gap_top.description"></div></div>
            <input type="number" id="layout-outer_gap_top" min="0" max="100">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.outer_gap_bottom.label"></div><div class="field-desc" data-i18n="settings.layout.outer_gap_bottom.description"></div></div>
            <input type="number" id="layout-outer_gap_bottom" min="0" max="100">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.centering_mode.label"></div><div class="field-desc" data-i18n="settings.layout.centering_mode.description"></div></div>
            <div class="combobox" id="cb-layout-centering_mode">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.center"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="center" data-i18n="settings.text.center"></div>
                <div class="combobox-option" data-value="just_in_view" data-i18n="settings.text.just_in_view"></div>
                <div class="combobox-option" data-value="on_overflow" data-i18n="settings.text.on_overflow"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.mouse_resize.label"></div><div class="field-desc" data-i18n="settings.layout.mouse_resize.description"></div></div>
            <div class="combobox" id="cb-layout-mouse_resize">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.mouse_resize_presets"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="presets" data-i18n="settings.text.mouse_resize_presets"></div>
                <div class="combobox-option" data-value="free" data-i18n="settings.text.mouse_resize_free"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.offscreen_mode.label"></div><div class="field-desc" data-i18n="settings.layout.offscreen_mode.description"></div></div>
            <div class="combobox" id="cb-layout-offscreen_mode">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.offscreen_mode_bleed"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="bleed" data-i18n="settings.text.offscreen_mode_bleed"></div>
                <div class="combobox-option" data-value="park" data-i18n="settings.text.offscreen_mode_park"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.center_columns.label"></div><div class="field-desc" data-i18n="settings.layout.center_columns.description"></div></div>
            <div class="combobox" id="cb-layout-center_columns">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.center_columns_off"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="off" data-i18n="settings.text.center_columns_off"></div>
                <div class="combobox-option" data-value="single" data-i18n="settings.text.center_columns_single"></div>
                <div class="combobox-option" data-value="fit" data-i18n="settings.text.center_columns_fit"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.center_past_edges.label"></div><div class="field-desc" data-i18n="settings.layout.center_past_edges.description"></div></div>
            <label class="toggle"><input type="checkbox" id="layout-center_past_edges"><span class="track"></span><span class="thumb"></span></label>
          </div>
        </div>
        <h3 class="section-subtitle" data-i18n="settings.text.width_presets"></h3>
        <p class="section-desc" data-i18n="settings.text.column_width_presets_as_viewport_fractions_used_for_width_cycling"></p>
        <div class="table-wrap">
          <table>
            <thead><tr><th data-i18n="settings.text.fraction"></th><th style="width:36px"></th></tr></thead>
            <tbody id="width-presets-body"></tbody>
          </table>
        </div>
        <div class="table-actions"><button class="btn btn-sm" onclick="addPresetRow('width',null)" data-i18n="settings.text.add_preset"></button></div>
        <div class="card" id="default-width-preset-card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.default_width_preset.label"></div><div class="field-desc" data-i18n="settings.layout.default_width_preset.description"></div></div>
            <div class="combobox" id="cb-layout-default_width_preset" aria-label="" data-i18n-aria-label="settings.text.default_width_preset_for_new_windows"></div>
          </div>
        </div>
        <h3 class="section-subtitle" data-i18n="settings.text.height_presets"></h3>
        <p class="section-desc" data-i18n="settings.text.window_height_presets_as_column_fractions_for_cycling_window_heights"></p>
        <div class="table-wrap">
          <table>
            <thead><tr><th data-i18n="settings.text.fraction"></th><th style="width:36px"></th></tr></thead>
            <tbody id="height-presets-body"></tbody>
          </table>
        </div>
        <div class="table-actions"><button class="btn btn-sm" onclick="addPresetRow('height',null)" data-i18n="settings.text.add_preset"></button></div>
        <h3 class="section-subtitle" data-i18n="settings.text.rows"></h3>
        <p class="section-desc" data-i18n="settings.text.multi_row_scrolling_strip_layout"></p>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.rows_split.label"></div><div class="field-desc" data-i18n="settings.layout.rows_split.description"></div></div>
            <input type="text" id="layout-rows-split" placeholder="100%">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.layout.rows_gap.label"></div><div class="field-desc" data-i18n="settings.layout.rows_gap.description"></div></div>
            <input type="number" id="layout-rows-gap" min="0" max="100">
          </div>
        </div>
        <h4 class="section-subtitle" style="margin-top:16px" data-i18n="settings.text.workspace_row_splits"></h4>
        <p class="section-desc" data-i18n="settings.text.row_splits_for_specific_workspaces_max_4_rows"></p>
        <div class="table-wrap">
          <table>
            <thead><tr><th style="width:40%" data-i18n="settings.text.workspaces"></th><th data-i18n="settings.layout.rows_split.label"></th><th style="width:36px"></th></tr></thead>
            <tbody id="workspace-rows-body"></tbody>
          </table>
        </div>
        <div class="table-actions"><button class="btn btn-sm" type="button" onclick="addWorkspaceRow({})" data-i18n="settings.text.add_workspace_row"></button></div>
        <h3 class="section-subtitle" data-i18n="settings.text.workspace_names"></h3>
        <p class="section-desc" data-i18n="settings.text.optional_labels_for_workspaces_1_9_shown_in_lwm_query_workspace_and_sent_to"></p>
        <div class="card" id="workspace-names-card"></div>
      </div>

      <!-- Appearance -->
      <div id="sec-appearance" class="section">
        <h2 class="section-title" data-i18n="settings.text.appearance"></h2>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.language.label"></div><div class="field-desc" data-i18n="settings.appearance.language.description"></div></div>
            <!-- Language autonyms are intentionally not translated. -->
            <div class="combobox" id="cb-appearance-language">
              <button class="combobox-trigger" type="button"><span class="combobox-text"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2 4l4 4 4-4"/></svg></button>
              <div class="combobox-popup"></div>
            </div>
          </div>
          <div class="info-bar" id="hc-info-bar" hidden>
            <svg class="info-bar-icon" viewBox="0 0 16 16">
              <path d="M8 1a7 7 0 100 14A7 7 0 008 1zm-.75 3.5a.75.75 0 011.5 0v4a.75.75 0 01-1.5 0v-4zm.75 7a.75.75 0 110-1.5.75.75 0 010 1.5z"/>
            </svg>
            <div class="info-bar-content">
              <span class="info-bar-title" data-i18n="settings.text.high_contrast_mode"></span><span class="info-bar-message" data-i18n="settings.text.border_color_is_overridden_by_the_system_highlight_color"></span>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.active_border.label"></div><div class="field-desc" data-i18n="settings.appearance.active_border.description"></div></div>
            <label class="toggle"><input type="checkbox" id="appearance-active_border"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.active_border_color.label"></div><div class="field-desc" data-i18n="settings.appearance.active_border_color.description"></div></div>
            <input type="color" id="appearance-active_border_color">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.active_border_width.label"></div><div class="field-desc" data-i18n="settings.appearance.active_border_width.description"></div></div>
            <input type="number" id="appearance-active_border_width" min="1" max="20">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.active_border_position.label"></div><div class="field-desc" data-i18n="settings.appearance.active_border_position.description"></div></div>
            <div class="combobox" id="cb-appearance-active_border_position">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.outside"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="outside" data-i18n="settings.text.outside"></div>
                <div class="combobox-option" data-value="inside" data-i18n="settings.text.inside"></div>
              </div>
            </div>
          </div>
          <div class="card-divider"></div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.tab_strip_height.label"></div><div class="field-desc" data-i18n="settings.appearance.tab_strip_height.description"></div></div>
            <input type="number" id="appearance-tab_strip_height" min="16" max="64">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.tab_strip_bg.label"></div><div class="field-desc" data-i18n="settings.appearance.tab_strip_bg.description"></div></div>
            <input type="color" id="appearance-tab_strip_bg">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.tab_strip_active_bg.label"></div><div class="field-desc" data-i18n="settings.appearance.tab_strip_active_bg.description"></div></div>
            <input type="color" id="appearance-tab_strip_active_bg">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.tab_strip_active_text.label"></div><div class="field-desc" data-i18n="settings.appearance.tab_strip_active_text.description"></div></div>
            <input type="color" id="appearance-tab_strip_active_text">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.tab_strip_inactive_text.label"></div><div class="field-desc" data-i18n="settings.appearance.tab_strip_inactive_text.description"></div></div>
            <input type="color" id="appearance-tab_strip_inactive_text">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.appearance.tab_strip_opacity.label"></div><div class="field-desc" data-i18n="settings.appearance.tab_strip_opacity.description"></div></div>
            <input type="number" id="appearance-tab_strip_opacity" min="0" max="255">
          </div>
        </div>
      </div>

      <!-- Behavior -->
      <div id="sec-behavior" class="section">
        <h2 class="section-title" data-i18n="settings.text.behavior"></h2>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.startup.auto_start.label"></div><div class="field-desc" data-i18n="settings.startup.auto_start.description"></div></div>
            <label class="toggle"><input type="checkbox" id="startup-auto_start" data-no-config><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.glazewm_compat.enabled.label"></div><div class="field-desc" data-i18n="settings.glazewm_compat.enabled.description"></div></div>
            <label class="toggle"><input type="checkbox" id="glazewm_compat-enabled"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.focus_new_windows.label"></div><div class="field-desc" data-i18n="settings.behavior.focus_new_windows.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-focus_new_windows"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.track_focus_changes.label"></div><div class="field-desc" data-i18n="settings.behavior.track_focus_changes.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-track_focus_changes"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.focus_follows_mouse.label"></div><div class="field-desc" data-i18n="settings.behavior.focus_follows_mouse.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-focus_follows_mouse"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.keep_awake.label"></div><div class="field-desc" data-i18n="settings.behavior.keep_awake.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-keep_awake"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.focus_follows_mouse_delay_ms.label"></div><div class="field-desc" data-i18n="settings.behavior.focus_follows_mouse_delay_ms.description"></div></div>
            <input type="number" id="behavior-focus_follows_mouse_delay_ms" min="50" max="2000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.focus_lock_modifier.label"></div><div class="field-desc" data-i18n="settings.behavior.focus_lock_modifier.description"></div></div>
            <div class="combobox" id="cb-behavior-focus_lock_modifier">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.focus_lock_none"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="none" data-i18n="settings.text.focus_lock_none"></div>
                <div class="combobox-option" data-value="Ctrl">Ctrl</div>
                <div class="combobox-option" data-value="Alt">Alt</div>
                <div class="combobox-option" data-value="Shift">Shift</div>
                <div class="combobox-option" data-value="Win">Win</div>
                <div class="combobox-option" data-value="F13">F13</div>
                <div class="combobox-option" data-value="F14">F14</div>
                <div class="combobox-option" data-value="F15">F15</div>
                <div class="combobox-option" data-value="F16">F16</div>
                <div class="combobox-option" data-value="F17">F17</div>
                <div class="combobox-option" data-value="F18">F18</div>
                <div class="combobox-option" data-value="F19">F19</div>
                <div class="combobox-option" data-value="F20">F20</div>
                <div class="combobox-option" data-value="F21">F21</div>
                <div class="combobox-option" data-value="F22">F22</div>
                <div class="combobox-option" data-value="F23">F23</div>
                <div class="combobox-option" data-value="F24">F24</div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.move_step.label"></div><div class="field-desc" data-i18n="settings.behavior.move_step.description"></div></div>
            <input type="number" id="behavior-move_step" min="1" max="1000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.mouse_follows_focus.label"></div><div class="field-desc" data-i18n="settings.behavior.mouse_follows_focus.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-mouse_follows_focus"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.workspace_edge_wrap.label"></div><div class="field-desc" data-i18n="settings.behavior.workspace_edge_wrap.description"></div></div>
            <div class="combobox" id="cb-behavior-workspace_edge_wrap">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.workspace_edge_off"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="off" data-i18n="settings.text.workspace_edge_off"></div>
                <div class="combobox-option" data-value="wrap" data-i18n="settings.text.workspace_edge_wrap"></div>
                <div class="combobox-option" data-value="clamp" data-i18n="settings.text.workspace_edge_clamp"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.skip_empty_workspaces.label"></div><div class="field-desc" data-i18n="settings.behavior.skip_empty_workspaces.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-skip_empty_workspaces"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.follow_window_to_workspace.label"></div><div class="field-desc" data-i18n="settings.behavior.follow_window_to_workspace.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-follow_window_to_workspace"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.focus_crosses_monitors.label"></div><div class="field-desc" data-i18n="settings.behavior.focus_crosses_monitors.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-focus_crosses_monitors"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.focus_wrap.label"></div><div class="field-desc" data-i18n="settings.behavior.focus_wrap.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-focus_wrap"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.move_crosses_monitors.label"></div><div class="field-desc" data-i18n="settings.behavior.move_crosses_monitors.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-move_crosses_monitors"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.move_window_across_rows.label"></div><div class="field-desc" data-i18n="settings.behavior.move_window_across_rows.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-move_window_across_rows"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.fullscreen_follows_focus.label"></div><div class="field-desc" data-i18n="settings.behavior.fullscreen_follows_focus.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-fullscreen_follows_focus"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.disable_snap_layouts.label"></div><div class="field-desc" data-i18n="settings.behavior.disable_snap_layouts.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-disable_snap_layouts"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.swap_chain_ghost_animation.label"></div><div class="field-desc" data-i18n="settings.behavior.swap_chain_ghost_animation.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-swap_chain_ghost_animation"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.floating_above_tiled.label"></div><div class="field-desc" data-i18n="settings.behavior.floating_above_tiled.description"></div></div>
            <label class="toggle"><input type="checkbox" id="behavior-floating_above_tiled"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.taskbar_buttons.label"></div><div class="field-desc" data-i18n="settings.behavior.taskbar_buttons.description"></div></div>
            <div class="combobox" id="cb-behavior-taskbar_buttons">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.hide_off_screen"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="hide_offscreen" data-i18n="settings.text.hide_off_screen"></div>
                <div class="combobox-option" data-value="hide_inactive_workspaces" data-i18n="settings.text.hide_inactive_workspaces"></div>
                <div class="combobox-option" data-value="show_all" data-i18n="settings.text.show_all"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.new_window_placement.label"></div><div class="field-desc" data-i18n="settings.behavior.new_window_placement.description"></div></div>
            <div class="combobox" id="cb-behavior-new_window_placement">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.new_column"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="new_column" data-i18n="settings.text.new_column"></div>
                <div class="combobox-option" data-value="in_column" data-i18n="settings.text.in_focused_column"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.plain_drag_action.label"></div><div class="field-desc" data-i18n="settings.behavior.plain_drag_action.description"></div></div>
            <div class="combobox" id="cb-behavior-plain_drag_action">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.drag_merge"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="merge" data-i18n="settings.text.drag_merge"></div>
                <div class="combobox-option" data-value="reorder" data-i18n="settings.text.drag_reorder"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.drag_modifier.label"></div><div class="field-desc" data-i18n="settings.behavior.drag_modifier.description"></div><div id="behavior-drag_modifier-error" class="field-error" role="alert" aria-live="polite" hidden></div></div>
            <input type="text" id="behavior-drag_modifier" data-i18n-placeholder="settings.behavior.drag_modifier.placeholder">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.new_window_monitor.label"></div><div class="field-desc" data-i18n="settings.behavior.new_window_monitor.description"></div></div>
            <div class="combobox" id="cb-behavior-new_window_monitor">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.opening_monitor"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="opening" data-i18n="settings.text.opening_monitor"></div>
                <div class="combobox-option" data-value="focused" data-i18n="settings.text.focused_monitor"></div>
                <div class="combobox-option" data-value="cursor" data-i18n="settings.text.cursor_monitor"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.fixed_size_windows.label"></div><div class="field-desc" data-i18n="settings.behavior.fixed_size_windows.description"></div></div>
            <div class="combobox" id="cb-behavior-fixed_size_windows">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.fixed_size_float"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="float" data-i18n="settings.text.fixed_size_float"></div>
                <div class="combobox-option" data-value="tile" data-i18n="settings.text.fixed_size_tile"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.overview.layout.label"></div><div class="field-desc" data-i18n="settings.overview.layout.description"></div></div>
            <div class="combobox" id="cb-overview-layout">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.overview_layout_grid"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="grid" data-i18n="settings.text.overview_layout_grid"></div>
                <div class="combobox-option" data-value="strip" data-i18n="settings.text.overview_layout_strip"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.overview.render.label"></div><div class="field-desc" data-i18n="settings.overview.render.description"></div></div>
            <div class="combobox" id="cb-overview-render">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.live_previews"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="live" data-i18n="settings.text.live_previews"></div>
                <div class="combobox-option" data-value="snapshot" data-i18n="settings.text.snapshots"></div>
                <div class="combobox-option" data-value="placeholder" data-i18n="settings.text.placeholder_icons"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.tab_close_action.label"></div><div class="field-desc" data-i18n="settings.behavior.tab_close_action.description"></div></div>
            <div class="combobox" id="cb-behavior-tab_close_action">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.close_window"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="close_window" data-i18n="settings.text.close_window"></div>
                <div class="combobox-option" data-value="untab" data-i18n="settings.text.untab"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.behavior.log_level.label"></div><div class="field-desc" data-i18n="settings.behavior.log_level.description"></div></div>
            <div class="combobox" id="cb-behavior-log_level">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.info"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option" data-value="trace" data-i18n="settings.text.trace"></div>
                <div class="combobox-option" data-value="debug" data-i18n="settings.text.debug"></div>
                <div class="combobox-option selected" data-value="info" data-i18n="settings.text.info"></div>
                <div class="combobox-option" data-value="warn" data-i18n="settings.text.warn"></div>
                <div class="combobox-option" data-value="error" data-i18n="settings.text.error"></div>
              </div>
            </div>
          </div>
        </div>
        <h3 class="section-subtitle" data-i18n="settings.text.animation"></h3>
        <p class="section-desc" data-i18n="settings.text.transition_timing_durations_in_milliseconds_0_snaps_instantly"></p>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.animation.layout_duration_ms.label"></div><div class="field-desc" data-i18n="settings.animation.layout_duration_ms.description"></div></div>
            <input type="number" id="animation-layout_duration_ms" min="0" max="2000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.animation.workspace_switch_duration_ms.label"></div><div class="field-desc" data-i18n="settings.animation.workspace_switch_duration_ms.description"></div></div>
            <input type="number" id="animation-workspace_switch_duration_ms" min="0" max="2000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.animation.scroll_duration_ms.label"></div><div class="field-desc" data-i18n="settings.animation.scroll_duration_ms.description"></div></div>
            <input type="number" id="animation-scroll_duration_ms" min="0" max="2000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.animation.overview_duration_ms.label"></div><div class="field-desc" data-i18n="settings.animation.overview_duration_ms.description"></div></div>
            <input type="number" id="animation-overview_duration_ms" min="0" max="2000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.animation.easing.label"></div><div class="field-desc" data-i18n="settings.animation.easing.description"></div></div>
            <div class="combobox" id="cb-animation-easing">
              <button class="combobox-trigger" type="button"><span class="combobox-text" data-i18n="settings.text.ease_out"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option" data-value="linear" data-i18n="settings.text.linear"></div>
                <div class="combobox-option" data-value="ease_in" data-i18n="settings.text.ease_in"></div>
                <div class="combobox-option selected" data-value="ease_out" data-i18n="settings.text.ease_out"></div>
                <div class="combobox-option" data-value="ease_in_out" data-i18n="settings.text.ease_in_out"></div>
              </div>
            </div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.animation.reduce_motion_on_battery.label"></div><div class="field-desc" data-i18n="settings.animation.reduce_motion_on_battery.description"></div></div>
            <label class="toggle"><input type="checkbox" id="animation-reduce_motion_on_battery"><span class="track"></span><span class="thumb"></span></label>
          </div>
        </div>
      </div>

      <!-- Hotkeys -->
      <div id="sec-hotkeys" class="section">
        <h2 class="section-title" data-i18n="settings.text.hotkeys"></h2>
        <div class="info-bar warning" id="hotkey-warn-bar" hidden>
          <svg class="info-bar-icon" viewBox="0 0 20 20" aria-hidden="true">
            <path d="M10 2.2a1.3 1.3 0 0 1 1.13.66l7.3 12.64A1.3 1.3 0 0 1 17.3 17.5H2.7a1.3 1.3 0 0 1-1.13-1.95L8.87 2.86A1.3 1.3 0 0 1 10 2.2Zm0 9.55a.85.85 0 0 0 .85-.85V7.4a.85.85 0 0 0-1.7 0v3.5c0 .47.38.85.85.85Zm0 1.2a.95.95 0 1 0 0 1.9.95.95 0 0 0 0-1.9Z"/>
          </svg>
          <div class="info-bar-content">
            <span class="info-bar-title" id="hotkey-warn-title"></span><span class="info-bar-message" id="hotkey-warn-msg"></span>
          </div>
          <button class="info-bar-close" title="" data-i18n-title="settings.text.dismiss" aria-label="" data-i18n-aria-label="settings.text.dismiss" onclick="document.getElementById('hotkey-warn-bar').hidden=true">&#10005;</button>
        </div>
        <div class="table-wrap">
          <table>
            <thead><tr><th data-i18n="settings.text.command"></th><th data-i18n="settings.text.key_binding"></th><th style="width:36px"></th></tr></thead>
            <tbody id="hotkeys-body"></tbody>
          </table>
        </div>
        <div class="table-actions"><button class="btn btn-sm" onclick="resetHotkeys()" data-i18n="settings.text.reset_to_defaults"></button></div>
      </div>

      <!-- Rules -->
      <div id="sec-rules" class="section">
        <h2 class="section-title" data-i18n="settings.text.window_rules"></h2>
        <div class="table-wrap">
          <table>
            <thead><tr><th data-i18n="settings.text.class"></th><th data-i18n="settings.text.title"></th><th data-i18n="settings.text.executable"></th><th data-i18n="settings.text.action"></th><th title="" data-i18n-title="settings.text.per_app_open_behavior" data-i18n="settings.text.options"></th><th style="width:36px"></th></tr></thead>
            <tbody id="rules-body"></tbody>
          </table>
        </div>
        <div class="table-actions"><button class="btn btn-sm" onclick="addRuleRow({})" data-i18n="settings.text.add_rule"></button></div>
      </div>

      <!-- Gestures -->
      <div id="sec-gestures" class="section">
        <h2 class="section-title" data-i18n="settings.text.gestures"></h2>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.enabled.label"></div><div class="field-desc" data-i18n="settings.gestures.enabled.description"></div></div>
            <label class="toggle"><input type="checkbox" id="gestures-enabled"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.wheel_swipes.label"></div><div class="field-desc" data-i18n="settings.gestures.wheel_swipes.description"></div></div>
            <label class="toggle"><input type="checkbox" id="gestures-wheel_swipes"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.raw_input.label"></div><div class="field-desc" data-i18n="settings.gestures.raw_input.description"></div></div>
            <label class="toggle"><input type="checkbox" id="gestures-raw_input"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.swipe_left.label"></div><div class="field-desc" data-i18n="settings.gestures.swipe_left.description"></div></div>
            <div class="combobox" id="cb-gestures-swipe_left" data-value="focus_left"></div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.swipe_right.label"></div><div class="field-desc" data-i18n="settings.gestures.swipe_right.description"></div></div>
            <div class="combobox" id="cb-gestures-swipe_right" data-value="focus_right"></div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.swipe_up.label"></div><div class="field-desc" data-i18n="settings.gestures.swipe_up.description"></div></div>
            <div class="combobox" id="cb-gestures-swipe_up" data-value="focus_up"></div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.gestures.swipe_down.label"></div><div class="field-desc" data-i18n="settings.gestures.swipe_down.description"></div></div>
            <div class="combobox" id="cb-gestures-swipe_down" data-value="focus_down"></div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" id="lbl-scroll-up" data-i18n="settings.gestures.scroll_up.label"></div><div class="field-desc" data-i18n="settings.gestures.scroll_up.description"></div></div>
            <div class="combobox" id="cb-gestures-scroll_up" data-value="focus_next"></div>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" id="lbl-scroll-down" data-i18n="settings.gestures.scroll_down.label"></div><div class="field-desc" data-i18n="settings.gestures.scroll_down.description"></div></div>
            <div class="combobox" id="cb-gestures-scroll_down" data-value="focus_prev"></div>
          </div>
        </div>
      </div>

      <!-- Snap Hints -->
      <div id="sec-snaphints" class="section">
        <h2 class="section-title" data-i18n="settings.text.snap_hints"></h2>
        <div class="card">
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.snaphints.enabled.label"></div><div class="field-desc" data-i18n="settings.snaphints.enabled.description"></div></div>
            <label class="toggle"><input type="checkbox" id="snaphints-enabled"><span class="track"></span><span class="thumb"></span></label>
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.snaphints.duration_ms.label"></div><div class="field-desc" data-i18n="settings.snaphints.duration_ms.description"></div></div>
            <input type="number" id="snaphints-duration_ms" min="50" max="2000">
          </div>
          <div class="field">
            <div class="field-info"><div class="field-label" data-i18n="settings.snaphints.opacity.label"></div><div class="field-desc" data-i18n="settings.snaphints.opacity.description"></div></div>
            <div class="slider-group">
              <input type="range" id="snaphints-opacity" min="0" max="255" oninput="document.getElementById('opacity-val').textContent=this.value">
              <span class="slider-val" id="opacity-val">128</span>
            </div>
          </div>
        </div>
      </div>

      <!-- Report an Issue -->
      <div id="sec-report" class="section">
        <h2 class="section-title" data-i18n="settings.report.title"></h2>
        <p class="section-desc" data-i18n="settings.report.guide"></p>
        <p class="section-desc" data-i18n="settings.report.long"></p>
        <div class="info-bar"><svg class="info-bar-icon" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 1a7 7 0 100 14A7 7 0 008 1zm-.75 3.5a.75.75 0 011.5 0v4a.75.75 0 01-1.5 0v-4zm.75 7a.75.75 0 110-1.5.75.75 0 010 1.5z"/></svg><div class="info-bar-content"><span class="info-bar-message" data-i18n="settings.report.privacy"></span></div></div>
        <div class="card">
          <div class="field stacked"><div class="field-info"><label class="field-label" for="report-title" data-i18n="settings.report.subject"></label></div><input type="text" id="report-title" data-no-config autocomplete="off"></div>
          <div class="field"><div class="field-info"><div class="field-label" id="report-category-label" data-i18n="settings.report.category"></div></div>
            <div class="combobox" id="report-category" data-no-config data-value="">
              <button class="combobox-trigger" type="button" aria-labelledby="report-category-label report-category-text"><span class="combobox-text" id="report-category-text" data-i18n="settings.report.unsure"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup">
                <div class="combobox-option selected" data-value="" data-i18n="settings.report.unsure"></div>
                <div class="combobox-option" data-value="Layout and scrolling" data-i18n="settings.report.layout"></div>
                <div class="combobox-option" data-value="Focus" data-i18n="settings.report.focus"></div>
                <div class="combobox-option" data-value="Hotkeys and gestures" data-i18n="settings.report.hotkeys"></div>
                <div class="combobox-option" data-value="Window rules" data-i18n="settings.report.rules"></div>
                <div class="combobox-option" data-value="Multiple monitors" data-i18n="settings.report.monitors"></div>
                <div class="combobox-option" data-value="Settings" data-i18n="settings.report.settings"></div>
                <div class="combobox-option" data-value="Performance" data-i18n="settings.report.performance"></div>
                <div class="combobox-option" data-value="Crash or freeze" data-i18n="settings.report.crash"></div>
                <div class="combobox-option" data-value="Other" data-i18n="settings.report.other"></div>
              </div>
            </div>
          </div>
          <div class="field stacked"><div class="field-info"><label class="field-label" for="report-actual" data-i18n="settings.report.actual"></label></div><textarea id="report-actual" data-no-config autocomplete="off"></textarea></div>
          <div class="field stacked"><div class="field-info"><label class="field-label" for="report-expected" data-i18n="settings.report.expected"></label></div><textarea id="report-expected" data-no-config autocomplete="off"></textarea></div>
          <div class="field stacked"><div class="field-info"><label class="field-label" for="report-repro" data-i18n="settings.report.repro"></label></div><textarea id="report-repro" data-no-config autocomplete="off"></textarea></div>
          <div class="field stacked"><div class="field-info"><label class="field-label" for="report-affected_apps" data-i18n="settings.report.apps"></label></div><input type="text" id="report-affected_apps" data-no-config autocomplete="off"></div>
          <div class="field"><div class="field-info"><div class="field-label" id="report-regression-label" data-i18n="settings.report.regression"></div></div>
            <div class="combobox" id="report-regression" data-no-config data-value="Not sure">
              <button class="combobox-trigger" type="button" aria-labelledby="report-regression-label report-regression-text"><span class="combobox-text" id="report-regression-text" data-i18n="settings.report.unsure"></span><svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg></button>
              <div class="combobox-popup"><div class="combobox-option selected" data-value="Not sure" data-i18n="settings.report.unsure"></div><div class="combobox-option" data-value="Yes" data-i18n="settings.report.yes"></div><div class="combobox-option" data-value="No" data-i18n="settings.report.no"></div></div>
            </div>
          </div>
          <div class="field"><div class="field-info"><div class="field-label" data-i18n="settings.report.version"></div></div><span id="report-version"></span></div>
          <div class="field"><div class="field-info"><div class="field-label" data-i18n="settings.report.windows"></div></div><span id="report-windows"></span></div>
          <div class="field"><div class="field-info"></div><div><button class="btn btn-sm btn-accent" type="button" id="report-submit" data-i18n="settings.report.submit" disabled></button> <button class="btn btn-sm" type="button" id="report-clear" data-i18n="settings.report.clear"></button></div></div>
          <div id="report-status" role="status"><div class="info-bar" id="report-status-bar" hidden><svg class="info-bar-icon" viewBox="0 0 16 16" aria-hidden="true"><path fill-rule="evenodd"/></svg><div class="info-bar-content"><span class="info-bar-message" id="report-status-text"></span></div></div></div>
        </div>
      </div>

      <!-- Troubleshooting -->
      <div id="sec-troubleshooting" class="section">
        <h2 class="section-title" data-i18n="settings.troubleshooting.title"></h2>
        <h3 class="section-subtitle" data-i18n="settings.troubleshooting.health"></h3>
        <div class="card" id="troubleshooting-health" aria-live="polite"></div>
        <h3 class="section-subtitle" data-i18n="settings.troubleshooting.saved_diagnostics"></h3>
        <div class="card">
          <div id="troubleshooting-files" aria-live="polite"></div>
          <div class="card-divider"></div>
          <div class="troubleshooting-actions">
            <button class="btn btn-sm" id="troubleshooting-refresh" data-i18n="settings.troubleshooting.refresh"></button>
            <button class="btn btn-sm" id="troubleshooting-reveal" data-i18n="settings.troubleshooting.reveal_folder"></button>
            <button class="btn btn-sm btn-accent" id="troubleshooting-create" data-i18n="settings.troubleshooting.create_snapshot"></button>
            <button class="btn btn-sm" id="troubleshooting-report" hidden data-i18n="settings.troubleshooting.report_issue"></button>
          </div>
          <div id="troubleshooting-status" role="status"><div class="info-bar" id="troubleshooting-status-bar" hidden><svg class="info-bar-icon" viewBox="0 0 16 16" aria-hidden="true"><path fill-rule="evenodd"/></svg><div class="info-bar-content"><span class="info-bar-message" id="troubleshooting-status-text"></span></div></div></div>
        </div>
      </div>
      <!-- End Troubleshooting -->

      <!-- About -->
      <div id="sec-about" class="section">
        <h2 class="section-title" data-i18n="settings.text.about"></h2>
        <div class="card about-card">
          <div class="about-header">
            <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="55.8 55 137.72 139.27" class="about-icon"><path fill="#30373b" d="M193.42 113.77c-4.61 34.32-25.38 66.18-64.94 80.49-1.37-11.15-8.1-35.25-19.51-37.32-8.88-1.65-11.91 10.04-24.29 10.04-10.61 0-17.14-8.12-17.14-15.47-5.42-1.4-5.45-9.13-7.45-14.2-.8-2.17-4.26-3.54-4.26-9.4 0-5.2 4.95-11 12.93-21.72 2.85-3.82 3.62-6 3.62-10.1 0-8.35 9.34-15.98 22.43-25.78-.74-6.7 2.37-15.31 8.4-15.31 3.2 0 4.55 2.65 13.24 7.5 3.71-.59 9.28-.91 14.7-.79 5.12-5.26 8.92-6.71 15.04-6.71 10.82 0 15.52 8.88 15.52 16.46v3.64c12.92 10.63 22.31 20.41 31.48 37.12.42.64.33.97.23 1.55"/><path fill="#f0e9d4" d="M130.01 186.78c-1.9-9.77-4.29-16.39-4.88-18.06-.32-.91.45-1.09.68-1.29 13.44-11.28 27.96-24.34 27.21-50.55-.1-1.65-2.54-3.79-2.91 0-1.99 20.16-11.99 31.08-27.2 30.6-8.1-.27-14.02.63-17.72 3.05 2.64-2.72 4.57-4.9 3.82-7.92-1.27-4.42-8.93-3.52-10.53-5.36-.76-1.88-2.29-1.53-2.57-.41-.32 1.22-1.72 1.47-2.88 1.67-4.92.86-10.85.46-17.32.46-1.55 0-1.64 2.02 0 2.25 4.9.69 11 .87 15.68-.11.78 1.5-.98 3.77-5.37 3.65-2.26-.05-4.06-.07-5.44-.05-1.67.03-1.92 2.11 0 2.45 1.82.35 4.14.65 4.51 2.53.32 1.5-1.61 1.5-3.01 1.03-3.45-.99-6.19-1.6-10.69-3.81-3.58-1.85-5.31-8.85-1.11-11.6 2.89-1.85 3.45-2.7 5.09-5.99.95-2.04-.68-4.07-2.95-2.3-2.26 1.76-2.21 1.91-4.61.5-1.99-1.11-4-.38-6.4.29-1.63.52-1.54-1.89-.23-4.18 3.53-6.02 12.31-15.67 14.99-21.47 1.27-3.02 1.13-5.1 1.45-7.97.75-6.01 16.49-19.11 27.29-23.73 6.32-2.82 14.07-3.73 23.06-3.64-1.22 2.61-2.49 4.94-5.29 5.84-1.4.23-1.67 1.05-1.58 2.05.14 1.07 1.03 1.36 2.1 1.27 3.98-.23 5.47-3.09 7.64-7.37 3.25-6.46 8.27-8.88 14.2-8.88 8.68 0 11.75 7.2 11.75 13.98 0 5.01-3.68 8.3-3.68 12.4 0 1.95.9 2.77.8 3.99-.23 2.86-4.73 6.16-5 10.01-.19 2.17.71 2.17 1.71 1.47 6.99-4.28 9.25-8.86 10.1-19.75 1.73.9 3.56 3.08 4.21 4.28-.85.47-2.02 1.21-2.02 2.86 0 1.52.42 1.75.42 3.4 0 1.85 2.59 2.59 3.19.64.6-1.94 1.29-2.85 3.29-2.61 2.26.32 2.91 2.38 2.91 4.7 0 1.31.41 2.61-.18 3.41-.85 1.08-2.35.12-3.62-1.21-1.84-2.08-3.78 0-3.6 1.85.37 3.01 4.06 5.19 7.13 4.72 2.63-.46 4.26-2.12 5.62-3.64 3.94 4.02 8.64 11.38 10.09 14.13-1.07 8.35-2.8 14.8-3.97 18.92-.42 1.41-1.36.23-1.78-.47-1.54-2.53-3.7-3-6.1-2.88-6.22.35-7.39 8.82-5.56 12.68 1.27 3.02 2.81 3.02 4.08 2.04 1.36-1.08.9-2.48.14-5.5-.65-2.85 1.66-4.13 3.2-3.43s1.64 2.47 2.19 5.99c.32 2.06-1.27 4.7-2.33 6.75-4.12 7.46-9.91 16.01-12.98 18.63-1.36.58-3.04-2.93-6.83-3.28-7.09-.72-9.84 5.91-8.3 12.25.51 2.27.19 2.62-.98 3.35-6.85 4.7-12.87 6.65-18.93 7.37"/><path fill="#f0e9d4" d="M71.81 150.52c.32 6.64 5.44 11.01 12.67 11.01 5.03 0 7.71-2.42 10.15-4.37-2.35-.75-4.61-.63-6.01-2.03-.85-.98-1.45-.87-2.9-.75-4.74.35-7.91-1.59-13.91-3.86M155.01 174.01l5.21-5c-1.17-1.65-3.1-1.77-4.17-1.3-2.26 1.07-2.44 3.6-1.84 6.02z"/><path fill="#f9f8f5" d="M77.02 101.01c.6.59 2.33 1.32 4.59 1.08 5.37-.61 7.48-2.38 8.5-3.46 2.17-2.42 2.92-2.07 6.26-1.96 4.04.15 8.12.74 11.96.86 1.55.12 1.36 2.54-.62 2.89-1.78.35-2.63.94-3.27 3.8-1 4.42-4.35 6.59-8.43 6.24-3.3-.35-5.99 0-7.98 2.18-2.4 2.85-8 8.65-9.12 12.51-.59 2.27-.27 2.81-.97 3.28-.96.53-1.86-1.32-4.21-.82-2.12.47-2.71 1.06-4.55-.09-1.55-.99-3.94-.5-5.77.09-2.4.82-3.2-.5-2.03-2.82 2.54-5.01 11.74-15.54 14.33-19.96 1.01-1.92 1.01-4.17 1.31-3.82"/><path fill="#30373b" d="M145.51 66.06c-7.34 0-11.69 11.92-12.86 16.3-.46 1.75.39 2.45 1.46 2.33 3.6-.35 6.14 1.05 6.88 4.07.75 3.13.84 5.2 2.77 5.2 2.4 0 3.05-5.2 3.05-9.05 0-3.54 4.31-6.07 4.31-11.55 0-4.28-2.17-7.3-5.61-7.3M130.97 101.36c-1.45-2.17-.44-3.25 1.24-2.9 3.02.73 3.87 5.53 3.64 7.6-.23 1.65-3.16 2.12-3.58 0-.55-2.31-.33-3.25-1.3-4.7M122.51 109.48c-1.84-1.65-1.37-3.42.61-3.42 3.49 0 5.75 3.13 5.61 7.39-.09 1.95.42 2.56.19 3.74-.33 1.52-3.91 1.52-3.91-1.13 0-2.87 0-4.64-2.5-6.58M134.61 113.9c1.4-1.53 4.14 0 5.1 2.52.6 1.65 1.55 1.3 2.1 1.65 1.36.7 1.36 2.1.94 3.94-.46 1.95-4.04 1.6-4.23-.67-.23-2.63-1.5-2.51-2.76-3.5-1.45-1.07-1.95-2.92-1.15-3.94M142.23 107.83c-.55-2.07.1-.95-.04-1.3-.65-1.75 2.75-.47 3.02 1.48.51 3.02-.04 5.08-1.68 5.08-1.72 0-.87-3.02-1.3-5.26M158.17 103.75c.55-2.63 2.19-2.04 2.94-1.45 1.84 1.33 2.48 2.85.94 5.71-1.17 2.32-2.02 2.1-3.33 2.06-1.94-.23-2.31-2.18-1.4-4.01.42-.85.65-1.28.85-2.31M171.92 109.95c1.27-3.86 5.48-3.13 7.74-1.61 2.45 1.65 1.9 4.18.17 4.3-1.72.11-2.19-1.41-3.26-.95-1.26.59-.46 2.36-.56 3.67-.22 1.65-1.86 1.77-2.93.37-1.36-1.84-1.77-4.12-1.16-5.78M177.98 118.42c.85-.7 1.31-.47 1.96-2 .8-1.94 4.2-.77 3.88 2.26-.33 2.74-1.87 4.8-4.31 4.68-3.03-.23-3.49-3.35-1.53-4.94M161.72 129.69c3.07 0 3.44 2.63 2.69 5.16-.46 1.64-.18 1.88-.69 2.73-1 1.65-4.4.73-4.91-1.33-.27-1.07.37-1.64-.27-3.29-.66-1.85.69-3.27 3.18-3.27M165.81 147.51c1.17-2.32 3.24-2.09 3.89.55 1.06 4.16-.97 9.63-6.57 10.1-2.85.23-3.12-2.04-2.32-3.69.95-2.06 3.02-1.6 3.77-3.36.65-1.42.51-2.15 1.23-3.6M155.72 145.42c1.89-.7 3.19.96 2.59 3.49-.55 2.28-3.29 2.4-4.74 4.34-1.64 2.43-4.85 2.78-5.22-.24-.42-3.29 1.12-4.6 3.06-4.6 2.4 0 2.86-2.42 4.31-2.99M143.21 161.45c2.3-1.41 3.89.54 3.14 2.81-.74 2.27-.56 1.92-.74 3.45-.33 2.38-4.26 2.61-5.43.18-1.27-2.86.09-4.8 3.03-6.44M136.03 174.36c1.4-1.76 3.8-1.41 3.98 1.01.18 2.53-1.18 4.47-3 4.35-2.17-.22-2.26-3.25-.98-5.36M163.04 115.73c2.69-.24 2.55 3.5 2.18 6.13-.46 2.75-2.09 2.87-2.84 2.75-2.31-.35-2.26-2.98-2.07-5.62.23-2.42 1.03-3.15 2.73-3.26M170.09 123.87c.23-1.77 1.39-1.78 2.04-1.66 1.59.35 1.59 1.9 1.22 3.1-.74 2.17-3.72 1.58-3.26-1.44M88.81 90.95c.6-3.74 2.14-6.49 4.54-6.26s2.77 3.86.78 6.99c-1.35 2.33-2 4.09-3.26 4.82-1.64.91-2.71-1.83-2.06-5.55M83.44 93.6c1.63-.73 2.1.53 1.87 2.18-.33 1.94-2.68 1.71-2.91.12-.23-1.29 0-1.89 1.04-2.3M104.11 74.91c2.68-.99 3.64 1.07 2.63 2.92-1.01 1.95-3.69 1.37-4.91 3.02-1.45 2.16-3.22 2.39-3.59.33-.6-2.86 2.09-4.92 5.87-6.27M113.71 71.4c2.69-.47 4.23 1.29 4.14 3.36-.14 2.06-2.13 1.95-3.13 1.25-1.11-.73-1.58-.38-2.23-.5-1.54-.35-1.68-3.56 1.22-4.11M111.68 79.63c1.94-.24 2.45.84 2.35 1.91-.22 1.66-1.95 1.77-3.22.86-1.26-1.08-.94-2.51.87-2.77M119.87 81.57c1.84-.47 2.75 1.48 2.52 2.89-.32 1.65-2.67 1.65-3.57.12-1.01-1.77-.41-2.68 1.05-3.01M123.07 87.71c2.17-.99 4.76.78 5.71 2.19 1.17 1.85-.66 3.17-2.2 2.58-1.55-.73-2.51-1.57-3.67-2.58-1.17-1.08-.8-1.67.16-2.19M138.92 99.21c.85-.98 2.3.09 2.12 1.74-.23 1.41-2.22 1.18-2.68-.23-.28-.91.05-1.02.56-1.51M123.39 95.36c2.31-.24 2.82 1.29 2.59 2.36-.42 1.86-2.54 1.74-3.61.91-1.45-1.22-.94-3.03 1.02-3.27M115.31 92.72c2.78-1.41 4 .44 3.31 2.5-.9 2.64-4.59 2.41-5.29 1.94-1.31-.95.09-3.38 1.98-4.44M107.93 86.11c2.49-.73 4.75.92 4.8 2.33.09 1.66-.46 2.28-1.91 2.28-1.68 0-3.18-.91-3.92-1.38-.85-.73-.58-2.67 1.03-3.23M98.92 88.18c.8-1.53 2.16-1.65 3.28-.92 1.27.92.52 2.2-.88 3.72-1.36 1.53-2.26 2.44-3.27 2.56-1.27.12-.67-2.63.87-5.36M87.41 109.13c.95-2.86 3.12-4.12 4.07-6.65.85-2.53.25-5.07 4.89-4.95 3.69.12 6.52.7 10.45.93 1.99.12 1.89 2.29-.65 2.41-2.35.11-3.1.58-3.75 2.85-1.11 3.73-4.41 5.04-7.35 4.46-3.02-.73-4.47.58-6.06 2.85-1.4 1.75-2.4.35-1.6-1.9"/><path fill="#f0e9d4" d="M98.83 100.31c1.45-.59 2.3.39 2.21 1.46-.23 1.52-1.96 1.64-2.87.84-1.06-.99-.46-1.89.66-2.3"/><path fill="#30373b" d="M116.01 101.36c2.9-.59 3.17 2.16 2.52 4.58s-2.48 2.19-3.03 1.95c-1.54-.6-.99-2.25-1.37-3.78-.51-1.85.29-2.4 1.88-2.75M104.89 113.71c2.54-.7 4.43.19 4.34 2.04-.18 1.95-2.4 2.3-4.39 1.83-2.12-.57-2.44-3.1.05-3.87M99.47 119.23c1.54-.12 3.27 1.19 3.64 2.38.42 1.3-1.03 1.65-2.58.75-1.93-1.17-2.78-3.02-1.06-3.13M92.72 118.81c.7-.98 2.01-.39 2.52.79.64 1.41-.1 2.14-1.32 1.55-1.21-.73-1.68-1.64-1.2-2.34M95.51 124.72c.91-.73 1.92-.11 2.1.97.23 1.21-1.08 1.67-1.88.82-.7-.73-.7-1.31-.22-1.79M102.31 128.08c1.01-1.41 2.41-.82 2.6.47.32 1.76-.58 2.67-1.8 2.44-1.5-.35-1.68-1.67-.8-2.91M108.11 130.81c1.22-1.53 3.39-1.18 3.53.35.18 1.85-1.13 2.75-2.72 2.52-1.59-.35-1.64-1.67-.81-2.87M117.76 131.34c2.85-.59 5.06.23 5.15 1.76.14 1.85-.82 2.21-2.89 2.21-2.99 0-3.99-.7-3.99-1.98-.09-1.17.42-1.64 1.73-1.99M116.03 139.61c2.17-.73 3.08.35 2.75 2-.42 1.85-2.68 1.73-3.15 1.62-1.4-.35-1.3-2.88.4-3.62M128.64 137.76c4.08-.9 5.97-.55 6.48 1.39.69 2.74-1.99 4.27-6.11 4.51-2.94.23-3.49-1.72-3.26-3.31.18-1.32 1.34-2.16 2.89-2.59M133.81 128.43c2.12-1.94 4.91 0 5.82 1.95 1.01 2.27-1.21 4.03-2.89 3.56-2.68-.84-4.72-3.7-2.93-5.51M119.07 121.39c1.54-1.09 3.04.22 4.58.8 1.64.59 3.62 0 4.47 1.76.8 1.76-.05 4.03-2.21 3.8-1.99-.23-3.1-2-5.5-2.35-2.07-.35-2.72-2.77-1.34-4.01M115.72 114.31c1.45-.69 2.2 0 2.11.91-.14 1.2-1.59 1.55-2.43 1.31-1.07-.35-.89-1.52.32-2.22M80.21 132.81c3.94-.12 8.5-.59 12.07-2.12 1.84-.73 2.79 1.53 1.16 2.51-2.4 1.41-8.72 1.98-13.32 1.86-1.78 0-1.83-2.16.09-2.25"/></svg>
            <div class="about-title-block">
              <!-- The product name is intentionally not translated. -->
              <div class="about-name">LeopardWM</div>
              <div class="about-version" data-i18n="settings.text.version_version"></div>
            </div>
          </div>
          <div class="about-desc" data-i18n="settings.text.a_scrollable_tiling_window_manager_for_windows_10_11_scroll_first_layout_wi"></div>
          <div class="about-divider"></div>
          <div class="about-meta">
            <div class="about-row"><span class="about-label" data-i18n="settings.text.created_by"></span><span class="about-value">Jose Cardama</span></div>
            <div class="about-row"><span class="about-label" data-i18n="settings.text.contributors"></span><a href="#" class="about-link" onclick="window.ipc.postMessage(JSON.stringify({action:'open_url',url:'https://github.com/jcardama/LeopardWM/graphs/contributors'}));return false;" data-i18n="settings.text.view_on_github"></a></div>
            <div class="about-row"><span class="about-label" data-i18n="settings.text.license"></span><span class="about-value">GPL-3.0</span></div>
            <div class="about-row"><span class="about-label" data-i18n="settings.text.source"></span><a href="#" class="about-link" onclick="window.ipc.postMessage(JSON.stringify({action:'open_url',url:'https://github.com/jcardama/LeopardWM'}));return false;">github.com/jcardama/LeopardWM</a></div>
          </div>
          <div class="about-divider"></div>
          <div class="about-legal">
            <div class="about-legal-title" data-i18n="settings.text.third_party_notices"></div>
            <div class="about-legal-text" data-i18n="settings.text.leopardwm_uses_open_source_libraries_licensed_under_mit_apache_2_0_mpl_2_0_"></div>
          </div>
          <div class="about-divider"></div>
          <a href="#" class="about-coffee" onclick="window.ipc.postMessage(JSON.stringify({action:'open_url',url:'https://buymeacoffee.com/jcardama'}));return false;">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M17 8h1a4 4 0 010 8h-1"/><path d="M3 8h14v9a4 4 0 01-4 4H7a4 4 0 01-4-4V8z"/><line x1="6" y1="2" x2="6" y2="4"/><line x1="10" y1="2" x2="10" y2="4"/><line x1="14" y1="2" x2="14" y2="4"/></svg>
            <span data-i18n="settings.text.buy_me_a_coffee"></span>
          </a>
        </div>
      </div>
    </div>

  </div>
</div>

<script>
var localeStrings = window._localeStrings || {};
function t(key, values) {
  return (Object.prototype.hasOwnProperty.call(localeStrings, key) ? localeStrings[key] : key).replace(/\{([A-Za-z_][A-Za-z_0-9]*)\}/g, function(match, name) {
    return values && Object.prototype.hasOwnProperty.call(values, name) ? String(values[name]) : match;
  });
}
function applyLocale(strings, language) {
  localeStrings = strings;
  document.documentElement.lang = language;
  document.querySelectorAll('[data-i18n]').forEach(function(el) {
    el.textContent = t(el.dataset.i18n, Object.assign({version: window._version}, el.dataset));
  });
  ['title', 'aria-label', 'placeholder'].forEach(function(attribute) {
    document.querySelectorAll('[data-i18n-' + attribute + ']').forEach(function(el) {
      el.setAttribute(attribute, t(el.getAttribute('data-i18n-' + attribute)));
    });
  });
  var windows = document.getElementById('report-windows');
  if (windows) {
    var version = window._windowsVersion || '';
    windows.textContent = version === 'Unknown' ? t('settings.report.unknown') :
      version.replace(/, Build ([^)]*)\)$/, function(_, build) { return ', ' + t('settings.report.build', {build: build}) + ')'; });
  }
}
function languageOptionsMarkup(languages) {
  return languages.map(function(language) {
    return '<div class="combobox-option" data-value="' + escAttr(language.identifier) + '">' + escHtml(language.name) + '</div>';
  }).join('');
}
var languageCombo = document.getElementById('cb-appearance-language');
if (languageCombo) {
  languageCombo.querySelector('.combobox-popup').innerHTML = languageOptionsMarkup(window._languages || []);
}
applyLocale(localeStrings, window._language || 'en');
function refreshLocale(strings, language) {
  if (document.documentElement.lang === language) return;
  applyLocale(strings, language);
  refreshCommandLabels();
  setCb('cb-appearance-language', language);
  document.querySelectorAll('.combobox').forEach(function(cb) {
    var selected = Array.from(cb.querySelectorAll('.combobox-option')).find(function(option) {
      return option.dataset.value === cb.dataset.value;
    });
    if (selected) cb.querySelector('.combobox-text').textContent = selected.textContent;
  });
  document.querySelectorAll('#rules-body tr').forEach(function(tr) {
    tr.querySelectorAll('.menu-item.has-sub').forEach(function(item) {
      var selected = item.querySelector('.menu-radio.selected');
      if (selected) item.querySelector('.menu-value').textContent = selected.textContent;
    });
    validateRuleColumnWidth(tr);
    updateRuleSummary(tr);
  });
  validateDragModifier();
  refreshDefaultWidthPresetOptions();
  refreshDuplicateWarnings();
  renderFailedHotkeys();
  updateScrollLabels();
}

/* ── Navigation ─────────────────────────────────────────────────────── */
function showSection(name) {
  document.querySelectorAll('.nav-item').forEach(function(a) { a.classList.toggle('active', a.dataset.section === name); });
  document.querySelectorAll('.section').forEach(function(s) { s.classList.toggle('active', s.id === 'sec-' + name); });
}
document.querySelectorAll('.nav-item[data-section]').forEach(function(link) {
  link.addEventListener('click', function(e) {
    e.preventDefault();
    showSection(link.dataset.section);
  });
});

/* ── ComboBox ───────────────────────────────────────────────────────── */
function closeCombobox(cb) {
  cb.classList.remove('open');
  cb.querySelector('.combobox-trigger').setAttribute('aria-expanded', 'false');
}
function syncComboboxOptions(cb) {
  cb.querySelectorAll('.combobox-option').forEach(function(opt) {
    opt.setAttribute('role', 'option');
    opt.setAttribute('aria-selected', String(opt.classList.contains('selected')));
    opt.tabIndex = -1;
  });
}
function initCombobox(cb) {
  var trigger = cb.querySelector('.combobox-trigger');
  var popup = cb.querySelector('.combobox-popup');
  trigger.setAttribute('aria-haspopup', 'listbox');
  trigger.setAttribute('aria-expanded', 'false');
  popup.setAttribute('role', 'listbox');
  function namePopup() {
    var labelledBy = trigger.getAttribute('aria-labelledby');
    var field = cb.closest('.field');
    var fieldLabel = field && field.querySelector('.field-label');
    var label = cb.getAttribute('aria-label') || (fieldLabel && fieldLabel.textContent.trim());
    if (labelledBy) {
      popup.removeAttribute('aria-label');
      popup.setAttribute('aria-labelledby', labelledBy);
    } else if (label) {
      popup.removeAttribute('aria-labelledby');
      popup.setAttribute('aria-label', label);
    } else {
      if (!trigger.id) {
        var id;
        do { id = 'combobox-trigger-' + (initCombobox.nextId = (initCombobox.nextId || 0) + 1); }
        while (document.getElementById(id));
        trigger.id = id;
      }
      popup.removeAttribute('aria-label');
      popup.setAttribute('aria-labelledby', trigger.id);
    }
  }
  namePopup();
  syncComboboxOptions(cb);
  trigger.addEventListener('click', function(e) {
    e.stopPropagation();
    if (trigger.disabled || cb.classList.contains('disabled')) return;
    document.querySelectorAll('.combobox.open').forEach(function(other) {
      if (other !== cb) closeCombobox(other);
    });
    document.querySelectorAll('.rule-opts.open').forEach(function(o) {
      o.classList.remove('open');
      o.querySelectorAll('.menu-item.subopen').forEach(function(m) { m.classList.remove('subopen'); });
      var tr = o.closest('tr'); if (tr && typeof updateRuleSummary === 'function') updateRuleSummary(tr);
    });
    if (!cb.classList.contains('open')) {
      /* Position popup using fixed coords from trigger rect. Anchor to the
         left edge normally, but flip to right-anchored when the trigger sits
         in the right half so the popup grows inward instead of clipping. */
      var rect = trigger.getBoundingClientRect();
      popup.style.minWidth = Math.max(rect.width, 100) + 'px';
      popup.style.width = 'auto';
      if (rect.left > window.innerWidth / 2) {
        popup.style.right = (window.innerWidth - rect.right) + 'px';
        popup.style.left = 'auto';
        popup.style.maxWidth = (rect.right - 8) + 'px';
      } else {
        popup.style.left = rect.left + 'px';
        popup.style.right = 'auto';
        popup.style.maxWidth = (window.innerWidth - rect.left - 8) + 'px';
      }
      var spaceBelow = window.innerHeight - rect.bottom - 8;
      var spaceAbove = rect.top - 8;
      if (spaceBelow >= spaceAbove) {
        popup.style.top = (rect.bottom + 4) + 'px';
        popup.style.bottom = 'auto';
        popup.style.maxHeight = (spaceBelow - 4) + 'px';
      } else {
        popup.style.bottom = (window.innerHeight - rect.top + 4) + 'px';
        popup.style.top = 'auto';
        popup.style.maxHeight = (spaceAbove - 4) + 'px';
      }
    }
    cb.classList.toggle('open');
    if (cb.classList.contains('open')) namePopup();
    trigger.setAttribute('aria-expanded', String(cb.classList.contains('open')));
    syncComboboxOptions(cb);
  });
  trigger.addEventListener('keydown', function(e) {
    if (trigger.disabled || cb.classList.contains('disabled')) return;
    if ((e.key === 'Enter' || e.key === ' ') && e.repeat) { e.preventDefault(); return; }
    if (cb.classList.contains('open') && (e.key === 'Escape' || e.key === 'Tab')) {
      if (e.key === 'Escape') e.preventDefault();
      closeCombobox(cb);
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      if (!cb.classList.contains('open')) trigger.click();
      var options = cb.querySelectorAll('.combobox-option');
      var selected = Array.from(options).find(function(o) { return o.classList.contains('selected'); });
      if (selected || options[0]) (selected || options[0]).focus();
    }
  });
  popup.addEventListener('click', function(e) {
    var opt = e.target.closest('.combobox-option');
    if (!opt || !popup.contains(opt) || trigger.disabled || cb.classList.contains('disabled')) return;
    e.stopPropagation();
    cb.querySelector('.combobox-text').textContent = opt.textContent;
    cb.dataset.value = opt.dataset.value;
    closeCombobox(cb);
    cb.querySelectorAll('.combobox-option').forEach(function(o) { o.classList.remove('selected'); });
    opt.classList.add('selected');
    syncComboboxOptions(cb);
    if (cb.dataset.noConfig !== undefined) cb.dispatchEvent(new Event('change'));
    else autoSave(0);
  });
  popup.addEventListener('keydown', function(e) {
    if (trigger.disabled || cb.classList.contains('disabled')) return;
    var options = Array.from(cb.querySelectorAll('.combobox-option'));
    var index = options.indexOf(document.activeElement);
    if (e.key === 'Escape') { e.preventDefault(); closeCombobox(cb); trigger.focus(); }
    else if (e.key === 'Tab') closeCombobox(cb);
    else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      if (e.repeat) return;
      if (index >= 0) { options[index].click(); trigger.focus(); }
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End') {
      e.preventDefault();
      if (!options.length) return;
      if (e.key === 'Home') index = 0;
      else if (e.key === 'End') index = options.length - 1;
      else index = Math.max(0, Math.min(options.length - 1, index + (e.key === 'ArrowDown' ? 1 : -1)));
      options[index].focus();
    }
  });
}
document.querySelectorAll('.combobox').forEach(function(cb) {
  if (cb.querySelector('.combobox-trigger')) initCombobox(cb);
});
function closePopups() {
  document.querySelectorAll('.combobox.open').forEach(closeCombobox);
  document.querySelectorAll('.rule-opts.open').forEach(function(o) {
    o.classList.remove('open');
    o.querySelectorAll('.menu-item.subopen').forEach(function(m) { m.classList.remove('subopen'); });
    var tr = o.closest('tr'); if (tr && typeof updateRuleSummary === 'function') updateRuleSummary(tr);
  });
}
document.addEventListener('click', closePopups);

/* ── High Contrast live detection ─────────────────────────────────── */
if (window.matchMedia) {
  window.matchMedia('(forced-colors: active)').addEventListener('change', function(e) {
    var bar = document.getElementById('hc-info-bar');
    var picker = document.getElementById('appearance-active_border_color');
    if (bar) bar.hidden = !e.matches;
    if (picker) picker.disabled = e.matches;
  });
}

/* ── Helpers ─────────────────────────────────────────────────────────── */
function val(id) { return document.getElementById(id).value; }
function num(id) { return parseInt(document.getElementById(id).value, 10) || 0; }
var selectedWidthPresetRow = null;
var selectedSecondaryWidthPresetRow = null;
var lastValidWidthPresets = [0.333, 0.5, 0.667];
var lastValidDefaultWidthPreset = 1;
var lastValidSecondaryWidthPreset = null;
var gestureCaptureSecs = 0;
function addPresetRow(kind, value) {
  var tbody = document.getElementById(kind + '-presets-body');
  var tr = document.createElement('tr');
  var v = (value != null) ? value : '';
  tr.innerHTML =
    '<td><input type="text" class="preset-val" value="' + v + '" placeholder="0.5"></td>' +
    '<td><button class="row-delete" onclick="removePresetRow(this,\'' + kind + '\')">' + deleteIcon + '</button></td>';
  tbody.appendChild(tr);
  wrapAllInputs(tr);
  tr.querySelector('input').addEventListener('input', function() {
    if (kind === 'width') refreshDefaultWidthPresetOptions();
    autoSave(500);
  });
}
function removePresetRow(button, kind) {
  var row = button.closest('tr');
  if (row === selectedWidthPresetRow) selectedWidthPresetRow = null;
  if (row === selectedSecondaryWidthPresetRow) selectedSecondaryWidthPresetRow = null;
  row.remove();
  if (kind === 'width') refreshDefaultWidthPresetOptions();
  autoSave(0);
}
function readPresetEntries(kind) {
  var entries = [];
  document.querySelectorAll('#' + kind + '-presets-body tr').forEach(function(row) {
    var value = parseFloat(row.querySelector('.preset-val').value.trim());
    if (!isNaN(value) && value > 0 && value <= 1) entries.push({ row: row, value: value });
  });
  return entries;
}
function readPresets(kind) {
  return readPresetEntries(kind).map(function(entry) { return entry.value; });
}
function refreshDefaultWidthPresetOptions(selectedValue) {
  var cb = document.getElementById('cb-layout-default_width_preset');
  var entries = readPresetEntries('width');
  var selectedIndex = entries.findIndex(function(entry) { return entry.row === selectedWidthPresetRow; });
  var trackedRowIsInvalid = selectedWidthPresetRow && selectedWidthPresetRow.isConnected && selectedIndex === -1;

  if (selectedValue != null) {
    var requested = parseInt(selectedValue, 10);
    var requestedRow = document.querySelectorAll('#width-presets-body tr')[requested - 1];
    selectedIndex = entries.findIndex(function(entry) { return entry.row === requestedRow; });
    if (selectedIndex === -1) selectedIndex = entries.length ? 0 : -1;
    selectedWidthPresetRow = selectedIndex >= 0 ? entries[selectedIndex].row : null;
  } else if (selectedIndex === -1) {
    selectedIndex = entries.length ? 0 : -1;
    if (!trackedRowIsInvalid) selectedWidthPresetRow = selectedIndex >= 0 ? entries[selectedIndex].row : null;
  }

  var chevron = '<svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg>';
  var triggerText = t('settings.text.no_valid_presets');
  var options = '';
  if (selectedIndex >= 0) {
    entries.forEach(function(entry, index) {
      var label = t('settings.text.preset_index_percent', {index: index + 1, percent: (entry.value * 100).toFixed(1).replace(/\.0$/, '')});
      if (index === selectedIndex) triggerText = label;
      options += '<div class="combobox-option' + (index === selectedIndex ? ' selected' : '') + '" data-value="' + (index + 1) + '">' + escHtml(label) + '</div>';
    });
    lastValidWidthPresets = entries.map(function(entry) { return entry.value; });
    lastValidDefaultWidthPreset = selectedIndex + 1;
  }
  if (entries.length) {
    var secondaryIndex = entries.findIndex(function(entry) { return entry.row === selectedSecondaryWidthPresetRow; });
    lastValidSecondaryWidthPreset = secondaryIndex >= 0 ? secondaryIndex + 1 : null;
  }
  cb.classList.remove('open');
  cb.innerHTML = '<button class="combobox-trigger" type="button"><span class="combobox-text">' + escHtml(triggerText) + '</span>' + chevron + '</button>' +
    '<div class="combobox-popup">' + options + '</div>';
  var trigger = cb.querySelector('.combobox-trigger');
  if (selectedIndex >= 0) {
    cb.dataset.value = String(selectedIndex + 1);
    cb.classList.remove('disabled');
    trigger.disabled = false;
  } else {
    cb.dataset.value = '';
    cb.classList.add('disabled');
    trigger.disabled = true;
  }
  initCombobox(cb);
  cb.querySelectorAll('.combobox-option').forEach(function(opt, index) {
    var entry = entries[index];
    opt.presetRow = entry.row;
    opt.addEventListener('click', function() {
      selectedWidthPresetRow = opt.presetRow;
      lastValidDefaultWidthPreset = parseInt(opt.dataset.value, 10);
    });
  });

  var onlyValidRow = entries.length === 1 ? entries[0].row : null;
  document.querySelectorAll('#width-presets-body tr').forEach(function(row) {
    row.querySelector('.row-delete').disabled = row === onlyValidRow;
  });
}
function checked(id) { return document.getElementById(id).checked; }
function setVal(id, v) { document.getElementById(id).value = v; }
function setChecked(id, v) { document.getElementById(id).checked = !!v; }
function cbVal(id) {
  var el = document.getElementById(id);
  return el ? (el.dataset.value || '') : '';
}
function setCb(id, value, showUnknown) {
  var cb = document.getElementById(id);
  if (!cb) return;
  cb.dataset.value = value;
  var matched = false;
  var opts = cb.querySelectorAll('.combobox-option');
  opts.forEach(function(o) {
    o.classList.remove('selected');
    if (o.dataset.value === value) {
      matched = true;
      o.classList.add('selected');
      cb.querySelector('.combobox-text').textContent = o.textContent;
    }
    o.setAttribute('aria-selected', String(o.classList.contains('selected')));
  });
  if (!matched && showUnknown) cb.querySelector('.combobox-text').textContent = value;
}
function hexToInput(hex) { return '#' + (hex || '000000').toLowerCase(); }
function inputToHex(v) { return v.replace('#', '').toUpperCase(); }

var configSnapshot = window._initConfig || {};
var configGeneration = 0;
function applyTrayConfig(cfg) {
  configSnapshot = cfg;
  setCb('cb-layout-centering_mode', cfg.layout.centering_mode);
  setCb('cb-layout-center_columns', cfg.layout.center_columns || 'off');
  setChecked('appearance-active_border', cfg.appearance.active_border);
  setChecked('behavior-focus_new_windows', cfg.behavior.focus_new_windows);
  setChecked('behavior-focus_follows_mouse', cfg.behavior.focus_follows_mouse);
  setChecked('behavior-keep_awake', cfg.behavior.keep_awake);
  setCb('cb-behavior-focus_lock_modifier', cfg.behavior.focus_lock_modifier || 'none');
  setCb('cb-behavior-taskbar_buttons', cfg.behavior.taskbar_buttons || 'hide_offscreen');
  setCb('cb-behavior-new_window_placement', cfg.behavior.new_window_placement || 'new_column');
}

/* ── Init ────────────────────────────────────────────────────────────── */
function init(cfg) {
  configGeneration++;
  configSnapshot = cfg;
  setChecked('glazewm_compat-enabled', cfg.glazewm_compat && cfg.glazewm_compat.enabled);
  setVal('layout-gap', cfg.layout.gap);
  setVal('layout-outer_gap_left', cfg.layout.outer_gap_left);
  setVal('layout-outer_gap_right', cfg.layout.outer_gap_right);
  setVal('layout-outer_gap_top', cfg.layout.outer_gap_top);
  setVal('layout-outer_gap_bottom', cfg.layout.outer_gap_bottom);
  var loadedSplit = (cfg.layout.rows && cfg.layout.rows.split) || ['100%'];
  var rowsSplit = loadedSplit.join(', ');
  setVal('layout-rows-split', rowsSplit);
  var globalSplit = document.getElementById('layout-rows-split');
  globalSplit._lastValidSplit = loadedSplit.slice();
  globalSplit._lastSplitText = globalSplit.value;
  delete globalSplit._rejectedSplitText;
  setVal('layout-rows-gap', (cfg.layout.rows && cfg.layout.rows.gap != null) ? cfg.layout.rows.gap : 8);
  var wsRowsBody = document.getElementById('workspace-rows-body');
  if (wsRowsBody) {
    wsRowsBody.innerHTML = '';
    var wsRows = (cfg.layout && cfg.layout.rows && cfg.layout.rows.workspaces) || [];
    wsRows.forEach(function(item) { addWorkspaceRow(item); });
  }
  document.getElementById('width-presets-body').innerHTML = '';
  lastValidWidthPresets = (cfg.layout.width_presets || [0.333,0.5,0.667]).slice();
  lastValidDefaultWidthPreset = cfg.layout.default_width_preset || 1;
  lastValidWidthPresets.forEach(function(v) { addPresetRow('width', v); });
  lastValidSecondaryWidthPreset = cfg.layout.secondary_default_width_preset == null
    ? null : cfg.layout.secondary_default_width_preset;
  selectedSecondaryWidthPresetRow = lastValidSecondaryWidthPreset != null
    ? document.querySelectorAll('#width-presets-body tr')[lastValidSecondaryWidthPreset - 1] : null;
  refreshDefaultWidthPresetOptions(cfg.layout.default_width_preset || 1);
  document.getElementById('height-presets-body').innerHTML = '';
  (cfg.layout.height_presets || [0.333,0.5,0.667]).forEach(function(v) { addPresetRow('height', v); });
  setCb('cb-layout-centering_mode', cfg.layout.centering_mode);
  setCb('cb-layout-mouse_resize', cfg.layout.mouse_resize || 'presets');
  setCb('cb-layout-offscreen_mode', cfg.layout.offscreen_mode || 'bleed');
  setCb('cb-layout-center_columns', cfg.layout.center_columns || 'off');
  setChecked('layout-center_past_edges', cfg.layout.center_past_edges);

  setCb('cb-appearance-language', cfg.appearance.language || 'en');
  setChecked('appearance-active_border', cfg.appearance.active_border);
  setVal('appearance-active_border_color', hexToInput(cfg.appearance.active_border_color));
  setVal('appearance-active_border_width', cfg.appearance.active_border_width);
  setCb('cb-appearance-active_border_position', cfg.appearance.active_border_position);
  setVal('appearance-tab_strip_height', cfg.appearance.tab_strip_height);
  setVal('appearance-tab_strip_bg', hexToInput(cfg.appearance.tab_strip_bg));
  setVal('appearance-tab_strip_active_bg', hexToInput(cfg.appearance.tab_strip_active_bg));
  setVal('appearance-tab_strip_active_text', hexToInput(cfg.appearance.tab_strip_active_text));
  setVal('appearance-tab_strip_inactive_text', hexToInput(cfg.appearance.tab_strip_inactive_text));
  setVal('appearance-tab_strip_opacity', cfg.appearance.tab_strip_opacity);

  if (cfg.high_contrast) {
    document.getElementById('hc-info-bar').hidden = false;
    document.getElementById('appearance-active_border_color').disabled = true;
  }

  setChecked('startup-auto_start', !!cfg.auto_start);
  setChecked('behavior-focus_new_windows', cfg.behavior.focus_new_windows);
  setChecked('behavior-track_focus_changes', cfg.behavior.track_focus_changes);
  setChecked('behavior-focus_follows_mouse', cfg.behavior.focus_follows_mouse);
  setChecked('behavior-keep_awake', cfg.behavior.keep_awake);
  setCb('cb-behavior-focus_lock_modifier', cfg.behavior.focus_lock_modifier || 'none');
  setVal('behavior-focus_follows_mouse_delay_ms', cfg.behavior.focus_follows_mouse_delay_ms);
  setVal('behavior-move_step', cfg.behavior.move_step);
  setChecked('behavior-mouse_follows_focus', cfg.behavior.mouse_follows_focus === true);
  setCb('cb-behavior-workspace_edge_wrap', cfg.behavior.workspace_edge_wrap || 'off');
  setChecked('behavior-skip_empty_workspaces', cfg.behavior.skip_empty_workspaces === true);
  setChecked('behavior-follow_window_to_workspace', cfg.behavior.follow_window_to_workspace === true);
  setChecked('behavior-focus_crosses_monitors', cfg.behavior.focus_crosses_monitors === true);
  setChecked('behavior-focus_wrap', cfg.behavior.focus_wrap === true);
  setChecked('behavior-move_crosses_monitors', cfg.behavior.move_crosses_monitors === true);
  setChecked('behavior-move_window_across_rows', cfg.behavior.move_window_across_rows === true);
  setChecked('behavior-fullscreen_follows_focus', cfg.behavior.fullscreen_follows_focus !== false);
  setChecked('behavior-disable_snap_layouts', cfg.behavior.disable_snap_layouts !== false);
  setChecked('behavior-swap_chain_ghost_animation', cfg.behavior.swap_chain_ghost_animation === true);
  setChecked('behavior-floating_above_tiled', cfg.behavior.floating_above_tiled === true);
  setCb('cb-behavior-taskbar_buttons', cfg.behavior.taskbar_buttons || 'hide_offscreen');
  setCb('cb-behavior-log_level', cfg.behavior.log_level);
  setCb('cb-behavior-tab_close_action', cfg.behavior.tab_close_action || 'close_window');
  setCb('cb-behavior-new_window_placement', cfg.behavior.new_window_placement || 'new_column');
  setCb('cb-behavior-plain_drag_action', cfg.behavior.plain_drag_action || 'merge');
  var dragMod = trimRustWhitespace(cfg.behavior.drag_modifier);
  lastValidDragModifier = !dragMod || /^none$/i.test(dragMod) ? 'none' : dragMod;
  setVal('behavior-drag_modifier', lastValidDragModifier === 'none' ? '' : lastValidDragModifier);
  validateDragModifier();
  setCb('cb-behavior-new_window_monitor', cfg.behavior.new_window_monitor || 'opening');
  setCb('cb-behavior-fixed_size_windows', cfg.behavior.fixed_size_windows || 'float');
  setCb('cb-overview-layout', (cfg.overview && cfg.overview.layout) || 'grid');
  setCb('cb-overview-render', (cfg.overview && cfg.overview.render) || 'live');

  if (cfg.hotkeys) {
    var raw = cfg.hotkeys.bindings || cfg.hotkeys;
    var bindings = {};
    var scrollMod = 'Ctrl+Alt';
    var disabled = [];
    for (var k in raw) {
      if (k === 'scroll_modifier') { scrollMod = raw[k]; }
      else if (k === 'disabled') { disabled = raw[k] || []; }
      else { bindings[k] = raw[k]; }
    }
    loadHotkeysSorted(bindings, scrollMod, disabled);
  }
  renderFailedHotkeys();

  document.getElementById('rules-body').innerHTML = '';
  if (cfg.window_rules) { cfg.window_rules.forEach(function(r) { addRuleRow(r); }); }

  setChecked('gestures-enabled', cfg.gestures.enabled);
  setChecked('gestures-wheel_swipes', cfg.gestures.wheel_swipes !== false);
  setChecked('gestures-raw_input', cfg.gestures.raw_input === true);
  setCb('cb-gestures-swipe_left', cfg.gestures.swipe_left, true);
  setCb('cb-gestures-swipe_right', cfg.gestures.swipe_right, true);
  setCb('cb-gestures-swipe_up', cfg.gestures.swipe_up, true);
  setCb('cb-gestures-swipe_down', cfg.gestures.swipe_down, true);
  setCb('cb-gestures-scroll_up', cfg.gestures.scroll_up, true);
  setCb('cb-gestures-scroll_down', cfg.gestures.scroll_down, true);
  gestureCaptureSecs = (cfg.gestures && cfg.gestures.diagnostic_capture_secs) || 0;
  updateScrollLabels();

  setChecked('snaphints-enabled', cfg.snap_hints.enabled);
  setVal('snaphints-duration_ms', cfg.snap_hints.duration_ms);
  setVal('snaphints-opacity', cfg.snap_hints.opacity);
  document.getElementById('opacity-val').textContent = cfg.snap_hints.opacity;

  var anim = cfg.animation || {};
  setVal('animation-layout_duration_ms', anim.layout_duration_ms != null ? anim.layout_duration_ms : 150);
  setVal('animation-workspace_switch_duration_ms', anim.workspace_switch_duration_ms != null ? anim.workspace_switch_duration_ms : 200);
  setVal('animation-scroll_duration_ms', anim.scroll_duration_ms != null ? anim.scroll_duration_ms : 200);
  setVal('animation-overview_duration_ms', anim.overview_duration_ms != null ? anim.overview_duration_ms : 150);
  setCb('cb-animation-easing', anim.easing || 'ease_out');
  setChecked('animation-reduce_motion_on_battery', anim.reduce_motion_on_battery !== false);

  var wsNames = (cfg.workspaces && cfg.workspaces.names) || [];
  var wsCard = document.getElementById('workspace-names-card');
  if (wsCard && !wsCard.hasChildNodes()) {
    for (var i = 1; i <= 9; i++) {
      var row = document.createElement('div');
      row.className = 'field';
      row.innerHTML = '<div class="field-info"><div class="field-label" data-i18n="settings.text.workspace_index" data-index="' + i + '">' + escHtml(t('settings.text.workspace_index', {index:i})) + '</div></div>' +
        '<input type="text" id="workspace-name-' + i + '" maxlength="32" placeholder="' + i + '">';
      wsCard.appendChild(row);
    }
    // These inputs are built after the init-time autosave wiring runs, so wire
    // them here or edits never trigger a save.
    wrapAllInputs(wsCard);
    wsCard.querySelectorAll('input').forEach(function(el) {
      el.addEventListener('input', function() { autoSave(500); });
    });
  }
  for (var j = 1; j <= 9; j++) {
    setVal('workspace-name-' + j, wsNames[j - 1] || '');
  }
}

function applyReloadConfig(cfg) {
  cfg = Object.assign({}, cfg, {
    high_contrast: !document.getElementById('hc-info-bar').hidden,
    auto_start: checked('startup-auto_start')
  });
  init(cfg);
}

/* ── Delete icon (X) ─────────────────────────────────────────────────── */
var deleteIcon = '<svg viewBox="0 0 12 12"><line x1="2" y1="2" x2="10" y2="10"/><line x1="10" y1="2" x2="2" y2="10"/></svg>';

/* The host catalog supplies display order, defaults, and fallback labels.
   Locales supply translated names; a test keeps English names in sync. */
var HOTKEY_CATALOG = window._hotkeyCatalog || [];
var HOTKEY_CATEGORIES = window._hotkeyCategories || [];
var hotkeyCollapsed = Object.create(null);
HOTKEY_CATEGORIES.forEach(function(category) { hotkeyCollapsed[category.id] = category.collapsed; });
hotkeyCollapsed.other = false;
var CMD_ORDER = HOTKEY_CATALOG.map(function(a) { return a.id; });
var CMD_LABELS = {};
var DEFAULT_HOTKEYS = {};
HOTKEY_CATALOG.forEach(function(a) {
  CMD_LABELS[a.id] = a.label;
  if (a.key) { DEFAULT_HOTKEYS[a.key] = a.id; }
});

function cmdLabel(cmd) {
  var localized = t('hotkeys.command.' + cmd);
  return localized === ('hotkeys.command.' + cmd) ? (CMD_LABELS[cmd] || cmd) : localized;
}
/* The catalog label may carry a " (detail)" suffix; the short form (before the
   parenthetical) is what the hotkeys list shows, with the full text in a tooltip. */
function cmdShortLabel(cmd) {
  var l = cmdLabel(cmd);
  var i = l.search(/[（(]/);
  return i === -1 ? l : l.slice(0, i).trimEnd();
}

function refreshCommandLabels() {
  document.querySelectorAll('#hotkeys-body tr[data-cmd]').forEach(function(tr) {
    var fullLabel = cmdLabel(tr.dataset.cmd);
    var shortLabel = cmdShortLabel(tr.dataset.cmd);
    var label = tr.querySelector('.hk-cmd-label');
    label.textContent = shortLabel;
    if (fullLabel === shortLabel) label.removeAttribute('title');
    else label.title = fullLabel;
  });
  document.querySelectorAll('[id^="cb-gestures-"]').forEach(function(cb) {
    cb.querySelectorAll('.combobox-option').forEach(function(option) {
      option.textContent = option.dataset.value === '' ? t('settings.text.no_action') : cmdLabel(option.dataset.value);
    });
    cb.querySelector('.combobox-text').textContent = cb.dataset.value === '' ? t('settings.text.no_action') : cmdLabel(cb.dataset.value);
  });
}

function updateScrollLabels() {
  var mod = readScrollModifier();
  var modDisplay = mod.split('+').map(function(s) { return s.trim(); }).join(' + ');
  var up = document.getElementById('lbl-scroll-up');
  var dn = document.getElementById('lbl-scroll-down');
  if (up) up.textContent = mod === 'none' ? t('settings.text.scroll_up_modifier_off') : t('settings.text.modifier_scroll_up', {modifier:modDisplay});
  if (dn) dn.textContent = mod === 'none' ? t('settings.text.scroll_down_modifier_off') : t('settings.text.modifier_scroll_down', {modifier:modDisplay});
}

/* Build gesture comboboxes from CMD_ORDER/CMD_LABELS */
function initGestureCombo(id) {
  var cb = document.getElementById(id);
  if (!cb) return;
  var chevron = '<svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg>';
  var current = cb.dataset.value || '';
  var options = '<div class="combobox-option' + (current === '' ? ' selected' : '') + '" data-value="" data-i18n="settings.text.no_action">' + escHtml(t('settings.text.no_action')) + '</div>' +
    CMD_ORDER.map(function(cmd) {
      return '<div class="combobox-option' + (cmd === current ? ' selected' : '') + '" data-value="' + cmd + '">' + cmdLabel(cmd) + '</div>';
    }).join('');
  var currentLabel = current === '' ? t('settings.text.no_action') : cmdLabel(current);
  cb.innerHTML = '<button class="combobox-trigger" type="button"><span class="combobox-text">' + escHtml(currentLabel) + '</span>' + chevron + '</button>' +
    '<div class="combobox-popup">' + options + '</div>';
  initCombobox(cb);
}
['cb-gestures-swipe_left','cb-gestures-swipe_right','cb-gestures-swipe_up','cb-gestures-swipe_down','cb-gestures-scroll_up','cb-gestures-scroll_down'].forEach(initGestureCombo);

/* Show key chords with friendly symbols (Bracket_Left -> [). Both the
   token and the symbol alias parse to the same key, and the catalog now
   ships symbols, so this mainly tidies older token-form configs on display. */
var KEY_SYMBOLS = {
  'BRACKET_LEFT': '[', 'BRACKET_RIGHT': ']', 'COMMA': ',', 'PERIOD': '.', 'MINUS': '-', 'EQUALS': '=',
  'SEMICOLON': ';', 'SLASH': '/', 'BACKTICK': '`', 'BACKSLASH': '\\', 'APOSTROPHE': "'"
};
function humanizeKey(chord) {
  var parts = (chord || '').split('+');
  var i = parts.length - 1;
  var sym = KEY_SYMBOLS[(parts[i] || '').trim().toUpperCase()];
  if (sym) { parts[i] = sym; }
  return parts.join('+');
}

/* Click-to-record hotkey capture. Command-row key fields are readonly
   recorders: click or press Enter to start, then press a combo. Emits the
   daemon's canonical form (symbol keys, fixed Ctrl+Alt+Win+Shift order).
   Bare Esc/Tab leave the field, bare Backspace clears the bind. */
var CODE_TO_KEY = {
  ArrowLeft: 'Left', ArrowRight: 'Right', ArrowUp: 'Up', ArrowDown: 'Down',
  Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown',
  Space: 'Space', Enter: 'Enter', Tab: 'Tab', Escape: 'Escape',
  NumpadAdd: 'NumpadAdd', NumpadSubtract: 'NumpadSubtract', NumpadMultiply: 'NumpadMultiply',
  NumpadDivide: 'NumpadDivide', NumpadDecimal: 'NumpadDecimal'
};
// Match punctuation to the virtual key the daemon's hook sees.
var PUNCTUATION_VK_TO_KEY = {
  0xBD: '-', 0xBB: '=', 0xBC: ',', 0xBE: '.', 0xDB: '[', 0xDD: ']',
  0xBA: ';', 0xBF: '/', 0xC0: '`', 0xDC: '\\', 0xDE: "'"
};
function codeToKey(code, key, keyCode) {
  var punctuation = PUNCTUATION_VK_TO_KEY[keyCode];
  if (punctuation !== undefined) return punctuation;
  if (/^Key[A-Z]$/.test(code)) {
    // Record the letter the layout produces (e.key), not the physical US
    // position, so the bind matches the VK the daemon's hook sees on Dvorak.
    if (typeof key === 'string' && /^[a-zA-Z]$/.test(key)) return key.toUpperCase();
    return code.slice(3);
  }
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^Numpad[0-9]$/.test(code)) return code;
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  return CODE_TO_KEY[code];
}
function chordParts(mods) {
  var parts = [];
  if (mods.ctrl) parts.push('Ctrl');
  if (mods.alt) parts.push('Alt');
  if (mods.win) parts.push('Win');
  if (mods.shift) parts.push('Shift');
  return parts;
}
/* Tell the daemon to start/stop keyboard-hook capture around recording, so the
   combo being captured doesn't also fire its bound action. */
var activeRecorder = null;
var activeRecorderState = null;
function postRecording(active) {
  try { window.ipc.postMessage(JSON.stringify({ action: 'set_recording', recording: active })); } catch (e) {}
}
function exitRecording(input) {
  var wasRecording = input.classList.contains('recording');
  input.classList.remove('recording');
  input.dataset.i18nPlaceholder = 'settings.text.e_g_ctrl_alt_h';
  input.placeholder = t('settings.text.e_g_ctrl_alt_h');
  if (activeRecorder === input) { activeRecorder = null; activeRecorderState = null; }
  if (wasRecording) { postRecording(false); }
}
function markHotkeyEdited(tr) {
  delete tr.dataset.key;
  delete tr.dataset.implicit;
}
function onRecordedChord(chord) {
  var input = activeRecorder;
  if (!input || !input.classList.contains('recording')) return;
  if (activeRecorderState) activeRecorderState.chorded = true;
  input.value = chord;
  markHotkeyEdited(input.closest('tr'));
  exitRecording(input);
  var wb = document.getElementById('hotkey-warn-bar');
  if (wb) wb.hidden = true;
  refreshDuplicateWarnings();
  autoSave(0);
}
/* F13–F24 may act as modifiers (held while another key completes the chord).
   Kept sorted F13..F24 so equivalent combos render identically. */
function fnModList(set) {
  return Array.from(set).sort(function(a, b) {
    return parseInt(a.slice(1), 10) - parseInt(b.slice(1), 10);
  });
}
function attachRecorder(input) {
  if (input.dataset.recBound) return;
  input.dataset.recBound = '1';
  var prevValue = '';
  /* F13–F24 currently held as modifiers this session, and whether a real key
     completed a chord while they were held (so a bare F-key release records the
     F-key itself rather than a combo). */
  var recorderState = { extraMods: new Set(), chorded: false };
  function resetExtra() { recorderState.extraMods.clear(); recorderState.chorded = false; }
  function startRecording() {
    if (input.classList.contains('recording')) return;
    prevValue = input.value;
    input.classList.add('recording');
    input.dataset.i18nPlaceholder = 'settings.text.press_shortcut_esc_to_cancel';
    input.placeholder = t('settings.text.press_shortcut_esc_to_cancel');
    input.value = '';
    resetExtra();
    activeRecorder = input;
    activeRecorderState = recorderState;
    postRecording(true);
  }
  input.addEventListener('mousedown', function(e) { if (e.button === 0) startRecording(); });
  input.addEventListener('blur', function() {
    if (input.classList.contains('recording')) { input.value = prevValue; exitRecording(input); }
    resetExtra();
  });
  /* Releasing an F13–F24 with no chord completed records the bare F-key as a
     trigger; otherwise it was only a modifier and is dropped from the held set. */
  input.addEventListener('keyup', function(e) {
    if (!input.classList.contains('recording')) return;
    if (!/^F(1[3-9]|2[0-4])$/.test(e.code) || !recorderState.extraMods.has(e.code)) return;
    recorderState.extraMods.delete(e.code);
    if (recorderState.extraMods.size === 0 && !recorderState.chorded) {
      e.preventDefault();
      input.value = e.code;
      markHotkeyEdited(input.closest('tr'));
      exitRecording(input);
      refreshDuplicateWarnings();
      autoSave(0);
    } else {
      var mods = { ctrl: e.ctrlKey, alt: e.altKey, win: e.metaKey, shift: e.shiftKey };
      input.value = chordParts(mods).concat(fnModList(recorderState.extraMods)).join('+') + '+…';
    }
  });
  input.addEventListener('keydown', function(e) {
    if (!input.classList.contains('recording')) {
      if (e.key === 'Enter') { e.preventDefault(); startRecording(); }
      return;
    }
    if (e.isComposing || e.keyCode === 229 || e.repeat) return;
    var mods = { ctrl: e.ctrlKey, alt: e.altKey, win: e.metaKey, shift: e.shiftKey };
    var noMods = !mods.ctrl && !mods.alt && !mods.win && !mods.shift;
    /* A modifier on its own: show the in-progress chord, keep recording. */
    if (/^(Control|Alt|Shift|Meta)(Left|Right)$/.test(e.code)) {
      e.preventDefault();
      input.value = chordParts(mods).concat(fnModList(recorderState.extraMods)).join('+') + '+…';
      return;
    }
    /* F13–F24: hold as a modifier in progress; a bare press is finalized on
       key-up if no real key follows. */
    if (/^F(1[3-9]|2[0-4])$/.test(e.code)) {
      e.preventDefault();
      recorderState.extraMods.add(e.code);
      input.value = chordParts(mods).concat(fnModList(recorderState.extraMods)).join('+') + '+…';
      return;
    }
    /* Bare Esc/Tab are control gestures, not binds. */
    if (e.code === 'Escape' && noMods) { e.preventDefault(); e.stopPropagation(); input.value = prevValue; exitRecording(input); return; }
    if (e.code === 'Tab' && noMods) { input.value = prevValue; exitRecording(input); return; }
    /* Bare Backspace/Delete clears the bind (parity with the old text box). */
    if ((e.code === 'Backspace' || e.code === 'Delete') && noMods) {
      e.preventDefault();
      input.value = '';
      markHotkeyEdited(input.closest('tr'));
      exitRecording(input);
      refreshDuplicateWarnings();
      autoSave(0);
      return;
    }
    var token = codeToKey(e.code, e.key, e.keyCode);
    if (!token) return; /* unmapped key: keep waiting */
    e.preventDefault();
    e.stopPropagation();
    recorderState.chorded = true;
    input.value = chordParts(mods).concat(fnModList(recorderState.extraMods)).concat(token).join('+');
    markHotkeyEdited(input.closest('tr'));
    exitRecording(input);
    var wb = document.getElementById('hotkey-warn-bar');
    if (wb) wb.hidden = true; /* the warning is snapshot-stale once a bind is fixed */
    refreshDuplicateWarnings();
    autoSave(0);
  });
}

function addHotkeyRow(key, cmd, extra, category, implicit) {
  var tbody = document.getElementById('hotkeys-body');
  var tr = document.createElement('tr');
  tr.dataset.cmd = cmd;
  tr.dataset.key = key;
  if (implicit) tr.dataset.implicit = '1';
  tr.dataset.category = category;
  tr.hidden = hotkeyCollapsed[category];
  if (extra) tr.dataset.extra = '1';
  /* Long labels carry a "(detail)" suffix; show the short name and move the
     parenthetical into a hover tooltip so the row stays one line. */
  var fullLabel = cmdLabel(cmd);
  var shortLabel = cmdShortLabel(cmd);
  var labelTitle = fullLabel === shortLabel ? '' : ' title="' + escAttr(fullLabel) + '"';
  tr.innerHTML =
    '<td class="hk-cmd-label"' + labelTitle + '>' + escHtml(shortLabel) + '</td>' +
    '<td><input type="text" class="hk-key hk-record" value="' + escAttr(humanizeKey(key)) + '" data-i18n-placeholder="settings.text.e_g_ctrl_alt_h" placeholder="' + escAttr(t('settings.text.e_g_ctrl_alt_h')) + '" readonly data-i18n-title="settings.text.click_or_press_enter_to_record_a_shortcut" title="' + escAttr(t('settings.text.click_or_press_enter_to_record_a_shortcut')) + '"><span class="hk-dup-note"></span></td>' +
    '<td><button class="row-delete" data-i18n-title="settings.text.reset_to_default" title="' + escAttr(t('settings.text.reset_to_default')) + '" onclick="resetHotkeyRow(this.closest(\'tr\'))">' + resetIcon + '</button></td>';
  tbody.appendChild(tr);
  wrapAllInputs(tr);
  attachRecorder(tr.querySelector('.hk-key'));
}

/* Canonicalize a combo so equivalent orderings, aliases, and Alt/LAlt
   collide while keeping distinct side-specific modifiers separate. */
function normalizeCombo(v) {
  var aliases = {
    CTRL: 'Ctrl', CONTROL: 'Ctrl', LCTRL: 'LCtrl', RCTRL: 'RCtrl',
    ALT: 'Alt', LALT: 'Alt', RALT: 'RAlt',
    WIN: 'Win', SUPER: 'Win', META: 'Win', LWIN: 'LWin', RWIN: 'RWin',
    SHIFT: 'Shift', LSHIFT: 'LShift', RSHIFT: 'RShift'
  };
  var parts = v.split('+').map(function(p) { return p.trim(); }).filter(Boolean);
  if (!parts.length) return '';
  var keyRaw = parts.pop();
  var keyUpper = keyRaw.toUpperCase();
  var key = KEY_SYMBOLS[keyUpper] || keyUpper;
  var has = Object.create(null);
  var extra = [];
  parts.forEach(function(p) {
    var upper = p.toUpperCase();
    if (aliases[upper]) {
      if (upper === 'LALT' || upper === 'ALT') has.LAlt = true;
      else has[aliases[upper]] = true;
    } else if (/^F(1[3-9]|2[0-4])$/.test(upper)) {
      has[upper] = true;
    } else {
      extra.push(p);
    }
  });
  var mods = [];
  if (has.LCtrl) mods.push('LCtrl');
  if (has.RCtrl) mods.push('RCtrl');
  if (has.Ctrl && !has.LCtrl && !has.RCtrl) mods.push('Ctrl');
  if (has.LAlt && has.RAlt) { mods.push('LAlt', 'RAlt'); }
  else if (has.RAlt) mods.push('RAlt');
  else if (has.LAlt) mods.push('Alt');
  if (has.LWin) mods.push('LWin');
  if (has.RWin) mods.push('RWin');
  if (has.Win && !has.LWin && !has.RWin) mods.push('Win');
  if (has.LShift) mods.push('LShift');
  if (has.RShift) mods.push('RShift');
  if (has.Shift && !has.LShift && !has.RShift) mods.push('Shift');
  for (var f = 13; f <= 24; f++) {
    var fn = 'F' + f;
    if (has[fn]) mods.push(fn);
  }
  return mods.concat(extra, key).join('+');
}

/* Flag any combo bound to more than one command. Pure client-side check run
   after every record/clear/reset; complements the daemon's OS-level warning. */
function refreshDuplicateWarnings() {
  var rows = document.querySelectorAll('#hotkeys-body tr[data-cmd]');
  var byCombo = {};
  rows.forEach(function(tr) {
    var v = tr.querySelector('.hk-key').value.trim();
    if (v) { var k = normalizeCombo(v); (byCombo[k] = byCombo[k] || []).push(tr); }
  });
  rows.forEach(function(tr) {
    var note = tr.querySelector('.hk-dup-note');
    if (!note) { return; }
    var v = tr.querySelector('.hk-key').value.trim();
    var group = v ? byCombo[normalizeCombo(v)] : null;
    if (group && group.length > 1) {
      var others = group.filter(function(t) { return t !== tr; })
        .map(function(t) { return cmdShortLabel(t.dataset.cmd); });
      note.textContent = t('settings.text.also_bound_to_commands', {commands:others.join(', ')});
    } else {
      note.textContent = '';
    }
  });
}

function escHtml(s) { return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;'); }

var resetIcon = '<svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><path d="M1.5 2v3h3"/><path d="M2.1 7.5a4 4 0 1 0 .5-4L1.5 5"/></svg>';

function defaultKeyForCmd(cmd) {
  for (var k in DEFAULT_HOTKEYS) { if (DEFAULT_HOTKEYS[k] === cmd) return k; }
  return '';
}

function resetHotkeyRow(tr) {
  var defKey = tr.dataset.extra ? '' : defaultKeyForCmd(tr.dataset.cmd);
  if (defKey || tr.dataset.extra) { tr.querySelector('.hk-key').value = defKey; markHotkeyEdited(tr); refreshDuplicateWarnings(); autoSave(0); }
}

/* Show a dismissible warning for binds Windows reserves below the keyboard
   hook, so they likely won't fire (window._failedHotkeys, set by the daemon). */
function renderFailedHotkeys() {
  var failed = window._failedHotkeys || [];
  var bar = document.getElementById('hotkey-warn-bar');
  if (!bar) { return; }
  if (!failed.length) { bar.hidden = true; return; }
  var n = failed.length;
  var combos = n === 1 ? failed[0]
    : n === 2 ? t('settings.hotkeys.list_pair', {first:failed[0], last:failed[1]})
    : t('settings.hotkeys.list_many', {first:failed.slice(0, -1).join(t('settings.hotkeys.list_separator')), last:failed[n - 1]});
  document.getElementById('hotkey-warn-title').textContent = t(n === 1
    ? 'settings.hotkeys.unsupported_one' : 'settings.hotkeys.unsupported_many', {count:n});
  document.getElementById('hotkey-warn-msg').textContent = t(n === 1
    ? 'settings.hotkeys.reserved_one' : 'settings.hotkeys.reserved_many', {combos:combos});
  bar.hidden = false;
}

function addHotkeyGroup(category, labelKey, fallback) {
  var tbody = document.getElementById('hotkeys-body');
  var tr = document.createElement('tr');
  tr.className = 'hk-group';
  tr.dataset.category = category;
  tr.innerHTML = '<td colspan="3"><button type="button" aria-expanded="' + !hotkeyCollapsed[category] + '">' +
    '<svg class="combobox-chevron" viewBox="0 0 12 12" aria-hidden="true"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg>' +
    '<span data-i18n="' + labelKey + '">' + escHtml(t(labelKey) === labelKey ? fallback : t(labelKey)) + '</span></button></td>';
  var button = tr.querySelector('button');
  button.addEventListener('click', function() {
    hotkeyCollapsed[category] = !hotkeyCollapsed[category];
    button.setAttribute('aria-expanded', String(!hotkeyCollapsed[category]));
    tbody.querySelectorAll('tr[data-category]').forEach(function(row) {
      if (row !== tr && row.dataset.category === category) row.hidden = hotkeyCollapsed[category];
    });
  });
  tbody.appendChild(tr);
}

function loadHotkeysSorted(bindings, scrollModifier, disabled) {
  var tbody = document.getElementById('hotkeys-body');
  tbody.innerHTML = '';
  var disabledSet = disabled || [];
  var cmdToKeys = Object.create(null);
  Object.entries(bindings).forEach(function(e) { (cmdToKeys[e[1]] = cmdToKeys[e[1]] || []).push(e[0]); });
  HOTKEY_CATEGORIES.forEach(function(category) {
    addHotkeyGroup(category.id, 'hotkeys.category.' + category.id, category.label);
    if (category.id === 'leopardwm') {
      var tr = document.createElement('tr');
      tr.dataset.special = 'scroll_modifier';
      tr.dataset.category = category.id;
      tr.hidden = hotkeyCollapsed[category.id];
      var scrollValue = scrollModifier || 'Ctrl+Alt';
      if (scrollValue.trim().toLowerCase() === 'none') scrollValue = '';
      tr.innerHTML =
        '<td class="hk-cmd-label" data-i18n="settings.text.scroll_modifier">' + escHtml(t('settings.text.scroll_modifier')) + '</td>' +
        '<td><input type="text" class="hk-key" value="' + escAttr(scrollValue) + '" data-i18n-placeholder="settings.text.scroll_modifier_placeholder" placeholder="' + escAttr(t('settings.text.scroll_modifier_placeholder')) + '"></td>' +
        '<td><button class="row-delete" data-i18n-title="settings.text.reset_to_default" title="' + escAttr(t('settings.text.reset_to_default')) + '" onclick="this.closest(\'tr\').querySelector(\'.hk-key\').value=\'Ctrl+Alt\';updateScrollLabels();autoSave(0);">' + resetIcon + '</button></td>';
      tbody.appendChild(tr);
      wrapAllInputs(tr);
      tr.querySelector('.hk-key').addEventListener('input', function() { updateScrollLabels(); autoSave(500); });
    }
    HOTKEY_CATALOG.filter(function(action) { return action.category === category.id; }).forEach(function(action) {
      var defKey = defaultKeyForCmd(action.id);
      /* Loaded configs already include every default not blocked by a binding or disabled command. */
      var implicit = !cmdToKeys[action.id] && disabledSet.indexOf(action.id) === -1 && defKey;
      var keys = cmdToKeys[action.id] || [disabledSet.indexOf(action.id) !== -1 || implicit ? '' : defKey];
      keys.forEach(function(key, index) { addHotkeyRow(key, action.id, index > 0, category.id, implicit); });
    });
  });
  var custom = Object.entries(bindings).filter(function(e) { return CMD_ORDER.indexOf(e[1]) === -1; });
  if (custom.length) {
    addHotkeyGroup('other', 'settings.hotkeys.group_other', 'Other');
    custom.forEach(function(e) { addHotkeyRow(e[0], e[1], false, 'other'); });
  }
  refreshDuplicateWarnings();
}

function resetHotkeys() {
  loadHotkeysSorted(DEFAULT_HOTKEYS, 'Ctrl+Alt');
  updateScrollLabels();
  autoSave(0);
}

function addRuleRow(r) {
  var tbody = document.getElementById('rules-body');
  var tr = document.createElement('tr');
  /* Keep the original rule object so fields without a control
     (width, height, future keys) survive a settings save. */
  tr._rule = r || {};
  var actionLabels = { tile:t('settings.text.tile'), float:t('settings.text.float'), ignore:t('settings.text.ignore') };
  var action = r.action || 'tile';
  var actionLabel = actionLabels[action] || action;
  var corner = r.corner_style || 'auto';
  var border = r.border === false ? 'hide' : 'show';
  var borderColorMode = r.border_color ? 'custom' : 'default';
  var borderKeys = { show: 'settings.text.rule_border_show', hide: 'settings.text.rule_border_hide' };
  var borderColorKeys = { default: 'settings.text.rule_border_color_default', custom: 'settings.text.rule_border_color_custom' };
  var cornerLabels = { auto: t('settings.text.auto'), square: t('settings.text.square'), rounded: t('settings.text.rounded'), small_rounded: t('settings.text.small_rounded') };
  var chevron = '<svg class="combobox-chevron" viewBox="0 0 12 12"><path d="M2.15 4.65a.5.5 0 01.7 0L6 7.79l3.15-3.14a.5.5 0 11.7.7l-3.5 3.5a.5.5 0 01-.7 0l-3.5-3.5a.5.5 0 010-.7z"/></svg>';
  var actionOpts = ['tile','float','ignore'].map(function(a) {
    var label = actionLabels[a];
    return '<div class="combobox-option' + (a === action ? ' selected' : '') + '" data-value="' + a + '" data-i18n="settings.text.' + a + '">' + escHtml(label) + '</div>';
  }).join('');
  var menuArrow = '<svg class="menu-arrow" viewBox="0 0 12 12"><path d="M4.35 2.15a.5.5 0 000 .7L7.79 6 4.35 9.15a.5.5 0 10.7.7l3.5-3.5a.5.5 0 000-.7l-3.5-3.5a.5.5 0 00-.7 0z"/></svg>';
  var cornerRadios = ['auto','square','rounded','small_rounded'].map(function(c) {
    return '<div class="menu-radio' + (c === corner ? ' selected' : '') + '" data-value="' + c + '" data-i18n="settings.text.' + c + '">' + escHtml(cornerLabels[c]) + '</div>';
  }).join('');
  var ws = (r.open_on_workspace >= 1 && r.open_on_workspace <= 9) ? String(r.open_on_workspace) : '';
  var wsRadios = ['','1','2','3','4','5','6','7','8','9'].map(function(w) {
    return '<div class="menu-radio' + (w === ws ? ' selected' : '') + '" data-value="' + w + '"' + (w === '' ? ' data-i18n="settings.text.none"' : '') + '>' + escHtml(w === '' ? t('settings.text.none') : w) + '</div>';
  }).join('');
  var slot = (r.open_in_column >= 1) ? String(r.open_in_column) : '';
  var row = (r.row >= 1 && r.row <= 4) ? String(r.row) : '';
  var maxWidth = r.match_max_width != null ? String(r.match_max_width) : '';
  var maxHeight = r.match_max_height != null ? String(r.match_max_height) : '';
  var columnWidth = r.column_width != null ? String(r.column_width) : '';
  tr.innerHTML =
    '<td><input type="text" class="rule-class" value="' + escAttr(r.match_class||'') + '" data-i18n-placeholder="settings.text.regex" placeholder="' + escAttr(t('settings.text.regex')) + '"></td>' +
    '<td><input type="text" class="rule-title" value="' + escAttr(r.match_title||'') + '" data-i18n-placeholder="settings.text.regex" placeholder="' + escAttr(t('settings.text.regex')) + '"></td>' +
    '<td><input type="text" class="rule-exe" value="' + escAttr(r.match_executable||'') + '" data-i18n-placeholder="settings.text.app_exe" placeholder="' + escAttr(t('settings.text.app_exe')) + '"></td>' +
    '<td><div class="combobox rule-action" data-value="' + action + '">' +
      '<button class="combobox-trigger" type="button"><span class="combobox-text">' + escHtml(actionLabel) + '</span>' + chevron + '</button>' +
      '<div class="combobox-popup">' + actionOpts + '</div>' +
    '</div></td>' +
    '<td><div class="rule-opts">' +
      '<button type="button" class="rule-opts-btn"><span class="rule-opts-summary" data-i18n="settings.text.options">' + escHtml(t('settings.text.options')) + '</span>' + chevron + '</button>' +
      '<div class="rule-opts-pop menu-flyout">' +
        '<div class="menu-item has-sub rule-workspace" data-value="' + ws + '">' +
          '<span class="menu-label" data-i18n="settings.text.open_on_workspace">' + escHtml(t('settings.text.open_on_workspace')) + '</span><span class="menu-value">' + escHtml(ws === '' ? t('settings.text.none') : ws) + '</span>' + menuArrow +
          '<div class="menu-sub">' + wsRadios + '</div></div>' +
        '<div class="menu-item input-row" data-i18n-title="settings.text.max_width_tooltip" title="' + escAttr(t('settings.text.max_width_tooltip')) + '"><span class="menu-label" data-i18n="settings.text.max_width">' + escHtml(t('settings.text.max_width')) + '</span>' +
          '<input type="number" min="1" step="1" class="rule-max-width opt-num" placeholder="-" value="' + escAttr(maxWidth) + '"></div>' +
        '<div class="menu-item input-row"><span class="menu-label" data-i18n="settings.text.max_height">' + escHtml(t('settings.text.max_height')) + '</span>' +
          '<input type="number" min="1" step="1" class="rule-max-height opt-num" placeholder="-" value="' + escAttr(maxHeight) + '"></div>' +
        '<div class="menu-item input-row"><span class="menu-label" data-i18n="settings.text.open_in_column">' + escHtml(t('settings.text.open_in_column')) + '</span>' +
          '<input type="number" min="1" class="rule-slot opt-num" placeholder="-" value="' + slot + '"></div>' +
        '<div class="menu-item input-row"><span class="menu-label" data-i18n="settings.text.open_on_row">' + escHtml(t('settings.text.open_on_row')) + '</span>' +
          '<input type="number" min="1" max="4" class="rule-row opt-num" placeholder="-" value="' + row + '"></div>' +
        '<div class="menu-item input-row" data-i18n-title="settings.text.column_width_tooltip" title="' + escAttr(t('settings.text.column_width_tooltip')) + '"><span class="menu-label" data-i18n="settings.text.column_width">' + escHtml(t('settings.text.column_width')) + '</span>' +
          '<input type="number" min="0.05" max="1" step="any" class="rule-column-width opt-num" data-i18n-placeholder="settings.text.auto" placeholder="' + escAttr(t('settings.text.auto')) + '" value="' + escAttr(columnWidth) + '"></div>' +
        '<div class="rule-column-width-error" role="alert" aria-live="polite" hidden></div>' +
        '<div class="menu-sep"></div>' +
        '<div class="menu-item menu-toggle rule-maximized' + (r.open_maximized ? ' checked' : '') + '"><span class="menu-label" data-i18n="settings.text.maximize_on_open">' + escHtml(t('settings.text.maximize_on_open')) + '</span></div>' +
        '<div class="menu-item menu-toggle rule-sticky' + (r.sticky ? ' checked' : '') + '"><span class="menu-label" data-i18n="settings.text.sticky_follows_workspaces">' + escHtml(t('settings.text.sticky_follows_workspaces')) + '</span></div>' +
        '<div class="menu-item menu-toggle rule-ignore-min-size' + (r.ignore_min_size ? ' checked' : '') + '" data-i18n-title="settings.text.ignore_min_size_tooltip" title="' + escAttr(t('settings.text.ignore_min_size_tooltip')) + '"><span class="menu-label" data-i18n="settings.text.ignore_min_size">' + escHtml(t('settings.text.ignore_min_size')) + '</span></div>' +
        '<div class="menu-sep"></div>' +
        '<div class="menu-item has-sub rule-corner" data-value="' + corner + '">' +
          '<span class="menu-label" data-i18n="settings.text.corners">' + escHtml(t('settings.text.corners')) + '</span><span class="menu-value">' + escHtml(cornerLabels[corner]) + '</span>' + menuArrow +
          '<div class="menu-sub">' + cornerRadios + '</div></div>' +
        '<div class="menu-item has-sub rule-border" data-value="' + border + '">' +
          '<span class="menu-label" data-i18n="settings.text.rule_border">' + escHtml(t('settings.text.rule_border')) + '</span><span class="menu-value">' + escHtml(t(borderKeys[border])) + '</span>' + menuArrow +
          '<div class="menu-sub">' + ['show','hide'].map(function(v) { return '<div class="menu-radio' + (v === border ? ' selected' : '') + '" data-value="' + v + '" data-i18n="' + borderKeys[v] + '">' + escHtml(t(borderKeys[v])) + '</div>'; }).join('') + '</div></div>' +
        '<div class="menu-item has-sub rule-border-color-mode" data-value="' + borderColorMode + '">' +
          '<span class="menu-label" data-i18n="settings.text.rule_border_color">' + escHtml(t('settings.text.rule_border_color')) + '</span><span class="menu-value">' + escHtml(t(borderColorKeys[borderColorMode])) + '</span>' + menuArrow +
          '<div class="menu-sub">' + ['default','custom'].map(function(v) { return '<div class="menu-radio' + (v === borderColorMode ? ' selected' : '') + '" data-value="' + v + '" data-i18n="' + borderColorKeys[v] + '">' + escHtml(t(borderColorKeys[v])) + '</div>'; }).join('') + '</div></div>' +
        '<div class="menu-item input-row"><span class="menu-label" data-i18n="settings.text.rule_border_color_custom">' + escHtml(t('settings.text.rule_border_color_custom')) + '</span><input type="color" class="rule-border-color" value="' + escAttr(hexToInput(r.border_color || '4285F4')) + '"></div>' +
      '</div>' +
    '</div></td>' +
    '<td><button class="row-delete" onclick="this.closest(\'tr\').remove();autoSave(0)">' + deleteIcon + '</button></td>';
  tbody.appendChild(tr);
  wrapAllInputs(tr);
  tr.querySelectorAll('input').forEach(function(el) {
    el.addEventListener('input', function() {
      validateRuleColumnWidth(tr);
      autoSave(500);
    });
  });
  tr.querySelectorAll('.rule-border-color').forEach(function(input) {
    input.addEventListener('input', function() {
      var mode = tr.querySelector('.rule-border-color-mode');
      mode.dataset.value = 'custom';
      mode.querySelector('.menu-value').textContent = t('settings.text.rule_border_color_custom');
      mode.querySelectorAll('.menu-radio').forEach(function(option) {
        option.classList.toggle('selected', option.dataset.value === 'custom');
      });
      autoSave(0);
    });
  });
  tr.querySelectorAll('.combobox').forEach(function(cb) { initCombobox(cb); });
  initRuleOptions(tr);
  validateRuleColumnWidth(tr);
  updateRuleSummary(tr);
}

function validateRuleColumnWidth(tr) {
  var input = tr.querySelector('.rule-column-width');
  if (!input) return true;
  var error = tr.querySelector('.rule-column-width-error');
  var raw = input.value.trim();
  var width = Number(raw);
  var valid = !input.validity.badInput &&
    (raw === '' || (Number.isFinite(width) && width >= 0.05 && width <= 1.0));
  var message = valid ? '' : t('settings.text.enter_a_finite_fraction_from_0_05_to_1_0_or_leave_this_blank');
  input.setCustomValidity(message);
  input.setAttribute('aria-invalid', String(!valid));
  if (error) {
    error.textContent = message;
    error.hidden = valid;
  }
  return valid;
}

/* Build the compact "WS5 · Col1 · Sticky" summary on the Options button. */
function updateRuleSummary(tr) {
  var parts = [];
  var cornerEl = tr.querySelector('.rule-corner');
  var corner = cornerEl ? cornerEl.dataset.value : 'auto';
  var cornerShort = { square: t('settings.text.square'), rounded: t('settings.text.round'), small_rounded: t('settings.text.smround') };
  if (corner && corner !== 'auto') parts.push(cornerShort[corner] || corner);
  var wsEl = tr.querySelector('.rule-workspace');
  if (wsEl && wsEl.dataset.value) parts.push(t('settings.text.ws_index', {index:wsEl.dataset.value}));
  var slotEl = tr.querySelector('.rule-slot');
  if (slotEl && slotEl.value.trim()) parts.push(t('settings.text.col_index', {index:slotEl.value.trim()}));
  var rowEl = tr.querySelector('.rule-row');
  if (rowEl && rowEl.value.trim()) parts.push(t('settings.text.row_index', {index:rowEl.value.trim()}));
  var maxWidthEl = tr.querySelector('.rule-max-width');
  var maxHeightEl = tr.querySelector('.rule-max-height');
  if (maxWidthEl && maxWidthEl.value.trim()) parts.push(t('settings.text.max_width') + ' ' + maxWidthEl.value.trim());
  if (maxHeightEl && maxHeightEl.value.trim()) parts.push(t('settings.text.max_height') + ' ' + maxHeightEl.value.trim());
  if (tr.querySelector('.rule-maximized').classList.contains('checked')) parts.push(t('settings.text.max'));
  if (tr.querySelector('.rule-sticky').classList.contains('checked')) parts.push(t('settings.text.sticky'));
  if (tr.querySelector('.rule-ignore-min-size').classList.contains('checked')) parts.push(t('settings.text.ignore_min_size'));
  var sum = tr.querySelector('.rule-opts-summary');
  if (sum) sum.textContent = parts.length ? parts.join(' · ') : t('settings.text.options');
}

function initRuleOptions(tr) {
  var cell = tr.querySelector('.rule-opts');
  var btn = tr.querySelector('.rule-opts-btn');
  var pop = tr.querySelector('.rule-opts-pop');
  btn.addEventListener('click', function(e) {
    e.stopPropagation();
    document.querySelectorAll('.rule-opts.open').forEach(function(o) {
      if (o !== cell) {
        o.classList.remove('open');
        o.querySelectorAll('.menu-item.subopen').forEach(function(m) { m.classList.remove('subopen'); });
        var t = o.closest('tr'); if (t) updateRuleSummary(t);
      }
    });
    document.querySelectorAll('.combobox.open').forEach(closeCombobox);
    if (cell.classList.contains('open')) {
      pop.querySelectorAll('.menu-item.subopen').forEach(function(m) { m.classList.remove('subopen'); });
    }
    if (!cell.classList.contains('open')) {
      /* Right-anchor to the button so the flyout grows inward (it lives in the
         right-side Options column) and never clips the right edge. */
      var rect = btn.getBoundingClientRect();
      pop.style.right = Math.max(8, window.innerWidth - rect.right) + 'px';
      pop.style.left = 'auto';
      pop.style.display = 'block';
      var popHeight = pop.offsetHeight;
      pop.style.display = '';
      var top = Math.min(rect.bottom + 4, window.innerHeight - popHeight - 8);
      pop.style.top = Math.max(8, top) + 'px'; pop.style.bottom = 'auto';
    } else {
      updateRuleSummary(tr);
    }
    cell.classList.toggle('open');
  });
  /* Clicks inside the flyout stay open; a click on the menu background (not an
     item) closes any open submenu. */
  pop.addEventListener('click', function(e) {
    e.stopPropagation();
    if (!e.target.closest('.menu-item.has-sub') && !e.target.closest('.menu-sub')) {
      pop.querySelectorAll('.menu-item.subopen').forEach(function(m) { m.classList.remove('subopen'); });
    }
  });
  pop.addEventListener('input', function() { updateRuleSummary(tr); });

  /* Submenu parents: clicking toggles the submenu, closing siblings. */
  pop.querySelectorAll('.menu-item.has-sub').forEach(function(item) {
    item.addEventListener('click', function(e) {
      if (e.target.closest('.menu-sub')) return; // handled by radio click
      e.stopPropagation();
      var wasOpen = item.classList.contains('subopen');
      pop.querySelectorAll('.menu-item.subopen').forEach(function(m) { m.classList.remove('subopen'); });
      if (!wasOpen) {
        item.classList.add('subopen');
        var sub = item.querySelector('.menu-sub');
        // Open inward (the flyout is right-anchored); flip if it would clip left.
        var subRect = sub.getBoundingClientRect();
        item.classList.toggle('sub-right', subRect.left < 8);
      }
    });
  });

  /* Radio items set the parent's value and label, then close the submenu. */
  pop.querySelectorAll('.menu-radio').forEach(function(opt) {
    opt.addEventListener('click', function(e) {
      e.stopPropagation();
      var parent = opt.closest('.menu-item.has-sub');
      parent.dataset.value = opt.dataset.value;
      parent.querySelector('.menu-value').textContent = opt.textContent;
      parent.querySelectorAll('.menu-radio').forEach(function(o) { o.classList.remove('selected'); });
      opt.classList.add('selected');
      parent.classList.remove('subopen');
      updateRuleSummary(tr);
      autoSave(0);
    });
  });

  /* Toggle items (Maximize, Sticky) flip a checkmark. */
  pop.querySelectorAll('.menu-item.menu-toggle').forEach(function(item) {
    item.addEventListener('click', function(e) {
      e.stopPropagation();
      item.classList.toggle('checked');
      updateRuleSummary(tr);
      autoSave(0);
    });
  });
}

function parseWorkspaceInput(val) {
  if (Array.isArray(val)) return val.slice();
  var list = [];
  String(val || '').split(',').forEach(function(part) {
    part = part.trim();
    if (!part) return;
    if (part.indexOf('-') !== -1) {
      var bounds = part.split('-');
      var start = parseInt(bounds[0], 10);
      var end = parseInt(bounds[1], 10);
      if (!isNaN(start) && !isNaN(end) && start <= end) {
        for (var i = Math.max(1, start); i <= Math.min(9, end); i++) {
          if (i >= 1 && i <= 9 && list.indexOf(i) === -1) list.push(i);
        }
      }
    } else {
      var n = parseInt(part, 10);
      if (!isNaN(n) && n >= 1 && n <= 9 && list.indexOf(n) === -1) list.push(n);
    }
  });
  return list;
}

function addWorkspaceRow(item) {
  var tbody = document.getElementById('workspace-rows-body');
  if (!tbody) return;
  var tr = document.createElement('tr');
  item = item || {};
  var wsVal = '';
  if (Array.isArray(item.workspaces)) {
    wsVal = item.workspaces.join(', ');
  } else if (item.workspaces != null) {
    wsVal = String(item.workspaces);
  }
  var splitVal = '';
  if (Array.isArray(item.split)) {
    splitVal = item.split.join(', ');
  } else if (item.split != null) {
    splitVal = String(item.split);
  }
  tr.innerHTML =
    '<td><input type="text" class="ws-row-workspaces" value="' + escAttr(wsVal) + '" placeholder="1, 2"></td>' +
    '<td><input type="text" class="ws-row-split" value="' + escAttr(splitVal) + '" placeholder="50%, 50%"></td>' +
    '<td><button class="row-delete" type="button" onclick="removeWorkspaceRow(this)">' + deleteIcon + '</button></td>';
  tbody.appendChild(tr);
  wrapAllInputs(tr);
  var splitInput = tr.querySelector('.ws-row-split');
  splitInput._lastValidSplit = Array.isArray(item.split) ? item.split.slice() : ['50%', '50%'];
  splitInput._lastSplitText = splitInput.value;
  tr.querySelectorAll('input').forEach(function(input) {
    input.addEventListener('input', function() {
      delete input._rejectedSplitText;
      input._splitRevision = (input._splitRevision || 0) + 1;
      autoSave(500);
    });
  });
}

function removeWorkspaceRow(button) {
  var tr = button.closest('tr');
  if (tr) tr.remove();
  autoSave(0);
}

function readRowSplit(input, fallback, splitReads) {
  function result(split, kind) {
    var value = split.slice();
    if (splitReads) splitReads.push({input: input, text: input.value, revision: input._splitRevision || 0, split: value, kind: kind});
    return value;
  }
  if (input._lastValidSplit && input.value === input._lastSplitText) return result(input._lastValidSplit, 'accepted');
  if (input._lastValidSplit && input.value === input._rejectedSplitText) return result(input._lastValidSplit, 'fallback');
  var parts = input.value.split(',').map(function(s) { return s.trim(); });
  var number = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i;
  var valid = parts.every(function(part) {
    var terms = part.replace(/%+$/, '').trim().split('/').map(function(s) { return s.trim(); });
    if (terms.length > 2 || !terms.every(function(s) { return number.test(s) && Number(s) > 0; })) return false;
    return Number.isFinite(terms.length === 2 ? Number(terms[0]) / Number(terms[1]) : Number(terms[0]));
  });
  return valid ? result(parts, 'candidate') : result(input._lastValidSplit || fallback, 'fallback');
}

function readWorkspaceRows(splitReads) {
  var rows = [];
  var list = document.querySelectorAll ? document.querySelectorAll('#workspace-rows-body tr') : [];
  list.forEach(function(tr) {
    var wsInput = tr.querySelector('.ws-row-workspaces');
    var splitInput = tr.querySelector('.ws-row-split');
    if (!wsInput || !splitInput) return;
    var wsList = parseWorkspaceInput(wsInput.value);
    if (wsList.length > 0) {
      rows.push({ workspaces: wsList, split: readRowSplit(splitInput, ['50%', '50%'], splitReads) });
    }
  });
  return rows;
}

function escAttr(s) { return escHtml(s || ''); }

function readConfig(splitReads) {
  var widthPresets = readPresets('width');
  var defaultWidthPreset = parseInt(cbVal('cb-layout-default_width_preset'), 10) || lastValidDefaultWidthPreset;
  if (!widthPresets.length) {
    widthPresets = lastValidWidthPresets.slice();
    defaultWidthPreset = lastValidDefaultWidthPreset;
  }
  var controlled = {
    layout: {
      gap: num('layout-gap'),
      outer_gap_left: num('layout-outer_gap_left'),
      outer_gap_right: num('layout-outer_gap_right'),
      outer_gap_top: num('layout-outer_gap_top'),
      outer_gap_bottom: num('layout-outer_gap_bottom'),
      width_presets: widthPresets,
      height_presets: readPresets('height'),
      default_width_preset: defaultWidthPreset,
      centering_mode: cbVal('cb-layout-centering_mode'),
      mouse_resize: cbVal('cb-layout-mouse_resize'),
      offscreen_mode: cbVal('cb-layout-offscreen_mode'),
      center_columns: cbVal('cb-layout-center_columns'),
      center_past_edges: checked('layout-center_past_edges'),
      rows: {
        workspaces: readWorkspaceRows(splitReads),
        split: readRowSplit(document.getElementById('layout-rows-split'), ['100%'], splitReads),
        gap: num('layout-rows-gap')
      }
    },
    appearance: {
      language: cbVal('cb-appearance-language'),
      active_border: checked('appearance-active_border'),
      active_border_color: inputToHex(val('appearance-active_border_color')),
      active_border_width: num('appearance-active_border_width'),
      active_border_position: cbVal('cb-appearance-active_border_position'),
      tab_strip_height: num('appearance-tab_strip_height'),
      tab_strip_bg: inputToHex(val('appearance-tab_strip_bg')),
      tab_strip_active_bg: inputToHex(val('appearance-tab_strip_active_bg')),
      tab_strip_active_text: inputToHex(val('appearance-tab_strip_active_text')),
      tab_strip_inactive_text: inputToHex(val('appearance-tab_strip_inactive_text')),
      tab_strip_opacity: num('appearance-tab_strip_opacity')
    },
    behavior: {
      focus_new_windows: checked('behavior-focus_new_windows'),
      new_window_monitor: cbVal('cb-behavior-new_window_monitor'),
      fixed_size_windows: cbVal('cb-behavior-fixed_size_windows'),
      track_focus_changes: checked('behavior-track_focus_changes'),
      focus_follows_mouse: checked('behavior-focus_follows_mouse'),
      keep_awake: checked('behavior-keep_awake'),
      focus_follows_mouse_delay_ms: num('behavior-focus_follows_mouse_delay_ms'),
      focus_lock_modifier: cbVal('cb-behavior-focus_lock_modifier'),
      move_step: num('behavior-move_step'),
      mouse_follows_focus: checked('behavior-mouse_follows_focus'),
      workspace_edge_wrap: cbVal('cb-behavior-workspace_edge_wrap'),
      skip_empty_workspaces: checked('behavior-skip_empty_workspaces'),
      follow_window_to_workspace: checked('behavior-follow_window_to_workspace'),
      focus_crosses_monitors: checked('behavior-focus_crosses_monitors'),
      focus_wrap: checked('behavior-focus_wrap'),
      move_crosses_monitors: checked('behavior-move_crosses_monitors'),
      move_window_across_rows: checked('behavior-move_window_across_rows'),
      fullscreen_follows_focus: checked('behavior-fullscreen_follows_focus'),
      disable_snap_layouts: checked('behavior-disable_snap_layouts'),
      swap_chain_ghost_animation: checked('behavior-swap_chain_ghost_animation'),
      floating_above_tiled: checked('behavior-floating_above_tiled'),
      taskbar_buttons: cbVal('cb-behavior-taskbar_buttons'),
      log_level: cbVal('cb-behavior-log_level'),
      tab_close_action: cbVal('cb-behavior-tab_close_action'),
      new_window_placement: cbVal('cb-behavior-new_window_placement'),
      plain_drag_action: cbVal('cb-behavior-plain_drag_action'),
      drag_modifier: readDragModifier()
    },
    hotkeys: Object.assign(readHotkeys(), {
      scroll_modifier: readScrollModifier(),
      disabled: readDisabledHotkeys()
    }),
    window_rules: readRules(),
    gestures: {
      enabled: checked('gestures-enabled'),
      wheel_swipes: checked('gestures-wheel_swipes'),
      raw_input: checked('gestures-raw_input'),
      swipe_left: cbVal('cb-gestures-swipe_left'), swipe_right: cbVal('cb-gestures-swipe_right'),
      swipe_up: cbVal('cb-gestures-swipe_up'), swipe_down: cbVal('cb-gestures-swipe_down'),
      scroll_up: cbVal('cb-gestures-scroll_up'), scroll_down: cbVal('cb-gestures-scroll_down'),
      diagnostic_capture_secs: gestureCaptureSecs
    },
    snap_hints: {
      enabled: checked('snaphints-enabled'),
      duration_ms: num('snaphints-duration_ms'),
      opacity: num('snaphints-opacity')
    },
    animation: {
      layout_duration_ms: num('animation-layout_duration_ms'),
      workspace_switch_duration_ms: num('animation-workspace_switch_duration_ms'),
      scroll_duration_ms: num('animation-scroll_duration_ms'),
      overview_duration_ms: num('animation-overview_duration_ms'),
      easing: cbVal('cb-animation-easing'),
      reduce_motion_on_battery: checked('animation-reduce_motion_on_battery')
    },
    workspaces: {
      names: readWorkspaceNames()
    },
    overview: {
      layout: cbVal('cb-overview-layout'),
      render: cbVal('cb-overview-render')
    },
    glazewm_compat: {
      enabled: checked('glazewm_compat-enabled'),
      port: configSnapshot.glazewm_compat ? configSnapshot.glazewm_compat.port : 6123
    }
  };
  if (lastValidSecondaryWidthPreset != null || (configSnapshot.layout && configSnapshot.layout.secondary_default_width_preset != null)) {
    controlled.layout.secondary_default_width_preset = lastValidSecondaryWidthPreset;
  }
  var result = JSON.parse(JSON.stringify(configSnapshot));
  delete result.high_contrast;
  delete result.auto_start;
  Object.keys(controlled).forEach(function(key) {
    if (key === 'hotkeys' || key === 'window_rules') result[key] = controlled[key];
    else result[key] = Object.assign({}, result[key], controlled[key]);
  });
  result.layout.rows = Object.assign({}, (configSnapshot.layout || {}).rows, controlled.layout.rows);
  return result;
}

function readWorkspaceNames() {
  var names = [];
  for (var i = 1; i <= 9; i++) {
    var el = document.getElementById('workspace-name-' + i);
    names.push(el ? el.value.trim() : '');
  }
  // Drop trailing empties so an all-blank list serializes as [].
  while (names.length > 0 && names[names.length - 1] === '') {
    names.pop();
  }
  return names;
}

function hotkeyRowKey(tr) {
  return tr.dataset.key !== undefined ? tr.dataset.key : tr.querySelector('.hk-key').value.trim();
}

function readHotkeys() {
  var b = {};
  document.querySelectorAll('#hotkeys-body tr[data-cmd]').forEach(function(tr) {
    var k = hotkeyRowKey(tr);
    var c = tr.dataset.cmd;
    if (k.trim() && c) b[k] = c;
  });
  return b;
}

/* Commands with a default and no remaining binding are recorded so the
   daemon's defaults-merge won't resurrect a binding the user cleared. */
function readDisabledHotkeys() {
  var bound = Object.create(null);
  document.querySelectorAll('#hotkeys-body tr[data-cmd]').forEach(function(tr) {
    if (tr.dataset.implicit) return;
    var k = hotkeyRowKey(tr);
    var c = tr.dataset.cmd;
    if (c) bound[c] = bound[c] || Boolean(k.trim());
  });
  return Object.keys(bound).filter(function(c) { return !bound[c] && defaultKeyForCmd(c); });
}

var lastValidDragModifier = 'none';
var RUST_WHITESPACE_EDGE = /^[\u0009-\u000D\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+|[\u0009-\u000D\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+$/g;
function trimRustWhitespace(s) {
  return String(s == null ? '' : s).replace(RUST_WHITESPACE_EDGE, '');
}
var DRAG_MODIFIER_TOKENS = Object.create(null);
[
  'CTRL', 'CONTROL', 'LCTRL', 'RCTRL',
  'ALT', 'LALT', 'RALT', 'MENU',
  'SHIFT', 'LSHIFT', 'RSHIFT',
  'WIN', 'SUPER', 'META', 'LWIN', 'RWIN'
].forEach(function(token) { DRAG_MODIFIER_TOKENS[token] = true; });
function isValidDragModifier(raw) {
  var trimmed = trimRustWhitespace(raw);
  if (!trimmed || /^none$/i.test(trimmed)) return true;
  var parts = trimmed.split('+');
  for (var i = 0; i < parts.length; i++) {
    var part = trimRustWhitespace(parts[i]);
    if (!/^[A-Za-z]+$/.test(part) || !DRAG_MODIFIER_TOKENS[part.toUpperCase()]) return false;
  }
  return true;
}
function validateDragModifier() {
  var input = document.getElementById('behavior-drag_modifier');
  if (!input) return true;
  var error = document.getElementById('behavior-drag_modifier-error');
  var valid = isValidDragModifier(input.value);
  var message = valid ? '' : t('settings.behavior.drag_modifier.invalid');
  input.setCustomValidity(message);
  input.setAttribute('aria-invalid', String(!valid));
  if (error) {
    error.textContent = message;
    error.hidden = valid;
  }
  return valid;
}
function readDragModifier() {
  var el = document.getElementById('behavior-drag_modifier');
  if (!el || !isValidDragModifier(el.value)) return lastValidDragModifier;
  var value = trimRustWhitespace(el.value);
  return !value || /^none$/i.test(value) ? 'none' : value;
}

function readScrollModifier() {
  var tr = document.querySelector('#hotkeys-body tr[data-special="scroll_modifier"]');
  if (!tr) return 'Ctrl+Alt';
  var value = tr.querySelector('.hk-key').value.trim();
  return !value || value.toLowerCase() === 'none' ? 'none' : value;
}

function readRules() {
  var rules = [];
  document.querySelectorAll('#rules-body tr').forEach(function(tr) {
    /* Start from the stashed original so fields without a control
       (width, height, future keys) are preserved; the displayed fields
       are then re-read from the inputs. */
    var r = Object.assign({}, tr._rule || {});
    delete r.match_class; delete r.match_title; delete r.match_executable;
    delete r.corner_style; delete r.border; delete r.border_color; delete r.open_on_workspace; delete r.open_maximized;
    delete r.column_width; delete r.open_in_column; delete r.row; delete r.sticky; delete r.ignore_min_size;
    delete r.match_max_width; delete r.match_max_height;
    var cls = tr.querySelector('.rule-class').value.trim();
    var title = tr.querySelector('.rule-title').value.trim();
    var exe = tr.querySelector('.rule-exe').value.trim();
    var actionCb = tr.querySelector('.rule-action');
    var cornerCb = tr.querySelector('.rule-corner');
    r.action = actionCb ? (actionCb.dataset.value || 'tile') : 'tile';
    var corner = cornerCb ? (cornerCb.dataset.value || 'auto') : 'auto';
    if (cls) r.match_class = cls;
    if (title) r.match_title = title;
    if (exe) r.match_executable = exe;
    if (corner !== 'auto') r.corner_style = corner;
    var borderEl = tr.querySelector('.rule-border');
    if (borderEl && borderEl.dataset.value === 'hide') r.border = false;
    var borderColorMode = tr.querySelector('.rule-border-color-mode');
    var borderColor = tr.querySelector('.rule-border-color');
    if (borderColorMode && borderColorMode.dataset.value === 'custom' && borderColor) r.border_color = inputToHex(borderColor.value);
    var wsEl = tr.querySelector('.rule-workspace');
    var wsv = wsEl ? parseInt(wsEl.dataset.value, 10) : NaN;
    if (wsv >= 1 && wsv <= 9) r.open_on_workspace = wsv;
    if (tr.querySelector('.rule-maximized').classList.contains('checked')) r.open_maximized = true;
    var slotEl = tr.querySelector('.rule-slot');
    var slotv = slotEl ? parseInt(slotEl.value, 10) : NaN;
    if (slotv >= 1) r.open_in_column = slotv;
    var rowEl = tr.querySelector('.rule-row');
    var rowv = rowEl ? parseInt(rowEl.value, 10) : NaN;
    if (rowv >= 1 && rowv <= 4) r.row = rowv;
    var maxWidthEl = tr.querySelector('.rule-max-width');
    var maxWidth = maxWidthEl ? Number(maxWidthEl.value.trim()) : NaN;
    if (Number.isInteger(maxWidth) && maxWidth >= 1) r.match_max_width = maxWidth;
    var maxHeightEl = tr.querySelector('.rule-max-height');
    var maxHeight = maxHeightEl ? Number(maxHeightEl.value.trim()) : NaN;
    if (Number.isInteger(maxHeight) && maxHeight >= 1) r.match_max_height = maxHeight;
    var columnWidthEl = tr.querySelector('.rule-column-width');
    var columnWidth = columnWidthEl ? Number(columnWidthEl.value.trim()) : NaN;
    if (columnWidthEl && columnWidthEl.value.trim() && Number.isFinite(columnWidth) &&
        columnWidth >= 0.05 && columnWidth <= 1.0) r.column_width = columnWidth;
    if (tr.querySelector('.rule-sticky').classList.contains('checked')) r.sticky = true;
    if (tr.querySelector('.rule-ignore-min-size').classList.contains('checked')) r.ignore_min_size = true;
    if (cls || title || exe) rules.push(r);
  });
  return rules;
}

/* ── Wrap inputs in .input-wrap for ::after accent line ───────────── */
function wrapInput(input) {
  if (input.parentElement && input.parentElement.classList.contains('input-wrap')) return;
  var wrap = document.createElement('span');
  wrap.className = 'input-wrap';
  input.parentNode.insertBefore(wrap, input);
  wrap.appendChild(input);
}
function wrapAllInputs(root) {
  (root || document).querySelectorAll('input[type="text"], input[type="number"], textarea').forEach(wrapInput);
}
wrapAllInputs();

function showInfoBar(bar, severity, text) {
  var icon = bar.querySelector('.info-bar-icon');
  var source = document.querySelector(severity === 'warning' || severity === 'error' ? '#hotkey-warn-bar .info-bar-icon' : '#hc-info-bar .info-bar-icon');
  icon.setAttribute('viewBox', severity === 'success' ? '0 0 16 16' : source.getAttribute('viewBox'));
  icon.querySelector('path').setAttribute('d', severity === 'success'
    ? 'M8 1a7 7 0 100 14A7 7 0 008 1zm-1 9.5L3.75 7.25l1.06-1.06L7 8.38l4.19-4.19 1.06 1.06z'
    : source.querySelector('path').getAttribute('d'));
  bar.classList.remove('success', 'warning', 'error');
  if (severity) bar.classList.add(severity);
  bar.querySelector('.info-bar-message').textContent = text;
  bar.hidden = false;
}

/* ── Report an Issue ── */
(function() {
  var names = ['title', 'category', 'actual', 'expected', 'repro', 'affected_apps', 'regression'];
  var fields = {};
  names.forEach(function(name) { fields[name] = document.getElementById('report-' + name); });
  var submit = document.getElementById('report-submit');
  function isCombo(name) { return name === 'category' || name === 'regression'; }
  function setField(name, value) {
    if (isCombo(name)) setCb('report-' + name, value);
    else fields[name].value = value;
  }
  function draft() {
    var result = {};
    names.forEach(function(name) { result[name] = isCombo(name) ? cbVal('report-' + name) : fields[name].value; });
    return result;
  }
  function persist() {
    window.ipc.postMessage(JSON.stringify({action: 'report_draft', draft: draft()}));
  }
  function update() {
    submit.disabled = !fields.title.value.trim() || !fields.actual.value.trim();
  }
  var saved = window._reportDraft || {};
  names.forEach(function(name) {
    if (typeof saved[name] === 'string') setField(name, saved[name]);
    function onChange() {
      update();
      persist();
    }
    fields[name].addEventListener('input', onChange);
    fields[name].addEventListener('change', onChange);
  });
  document.getElementById('report-version').textContent = window._version || '';
  document.getElementById('report-clear').addEventListener('click', function() {
    names.forEach(function(name) { setField(name, name === 'regression' ? 'Not sure' : ''); });
    document.getElementById('report-status-bar').hidden = true;
    update();
    persist();
  });
  submit.addEventListener('click', function() {
    update();
    if (submit.disabled) return;
    persist();
    window.ipc.postMessage(JSON.stringify({action: 'report_issue', report: draft()}));
  });
  window.reportStatus = function(status) {
    var message = status.file ? (status.error ? t('settings.report.reveal_error', status) : t('settings.report.snapshot_ok', status)) : t('settings.report.snapshot_error', status);
    if (status.truncated) message += ' ' + t(status.copied ? 'settings.report.copied' : 'settings.report.copy_failed');
    var severity = !status.file ? 'error' : (status.error || (status.truncated && !status.copied)) ? 'warning' : 'success';
    var bar = document.getElementById('report-status-bar');
    showInfoBar(bar, severity, message);
    // The result sits below Submit, which can be at the bottom edge of the pane.
    bar.scrollIntoView({block: 'nearest'});
  };
  update();
})();

/* ── Auto-save ────────────────────────────────────────────────────── */
var _saveTimer = null;
var _pendingSave = null;
var _nextSaveId = 0;
var _saveQueued = false;
var _saveRetryTimer = null;
var _closingSettings = false;
var _closeSent = false;
function finishSettingsClose() {
  if (_closeSent) return;
  _closeSent = true;
  window.ipc.postMessage(JSON.stringify({ action: 'finish_close' }));
}
function flushSaveTimer() {
  if (_saveTimer === null) return;
  clearTimeout(_saveTimer);
  _saveTimer = null;
  _saveQueued = true;
}
window.lwmRequestClose = function() {
  if (_closingSettings) return;
  _closingSettings = true;
  flushSaveTimer();
  if (_saveQueued) {
    if (!_pendingSave) sendSave();
  } else {
    finishSettingsClose();
  }
};
function requestSaveResult(id) {
  _saveRetryTimer = setTimeout(function() {
    if (!_pendingSave || _pendingSave.id !== id) return;
    window.ipc.postMessage(JSON.stringify({ action: 'save_result', id: id }));
    requestSaveResult(id);
  }, 2000);
}
function sendSave() {
  if (_pendingSave) { _saveQueued = true; return; }
  _saveQueued = false;
  var splitReads = [];
  var config = readConfig(splitReads);
  var id = ++_nextSaveId;
  _pendingSave = { id: id, inputs: splitReads, generation: configGeneration, dragModifier: config.behavior.drag_modifier };
  window.ipc.postMessage(JSON.stringify({ action: 'save', id: id, config: config }));
  requestSaveResult(id);
}
window.lwmSaveResult = function(id, success) {
  if (!_pendingSave || _pendingSave.id !== id || typeof success !== 'boolean') return;
  clearTimeout(_saveRetryTimer);
  var sameGeneration = _pendingSave.generation === configGeneration;
  var inputs = sameGeneration ? _pendingSave.inputs : [];
  var dragModifier = _pendingSave.dragModifier;
  _pendingSave = null;
  if (success && sameGeneration) lastValidDragModifier = dragModifier;
  inputs.forEach(function(item) {
    if (success) {
      // A serialized fallback is already the accepted split; keep its text association.
      item.input._lastValidSplit = item.split;
      if (item.kind !== 'fallback') {
        item.input._lastSplitText = item.text;
        if (item.input._rejectedSplitText === item.text) delete item.input._rejectedSplitText;
      }
    } else if (item.kind === 'candidate' && item.input.value === item.text && (item.input._splitRevision || 0) === item.revision) {
      item.input._rejectedSplitText = item.text;
    }
  });
  if (_closingSettings) flushSaveTimer();
  if (_saveQueued) sendSave();
  else if (_closingSettings) finishSettingsClose();
};
function autoSave(delay) {
  clearTimeout(_saveTimer);
  _saveQueued = false;
  _saveTimer = setTimeout(function() {
    _saveTimer = null;
    sendSave();
  }, delay || 0);
}

/* Immediate: toggles, color pickers, comboboxes, sliders */
document.querySelectorAll('input[type="checkbox"], input[type="color"], input[type="range"]').forEach(function(el) {
  if (el.hasAttribute('data-no-config')) return;
  el.addEventListener('input', function() { autoSave(0); });
});

/* Auto-start toggle — registry-backed, separate from config save */
(function() {
  var el = document.getElementById('startup-auto_start');
  if (!el) return;
  el.addEventListener('change', function() {
    window.ipc.postMessage(JSON.stringify({ action: 'set_auto_start', enabled: el.checked }));
  });
})();

/* Debounced: text and number inputs */
document.querySelectorAll('input[type="text"], input[type="number"]').forEach(function(el) {
  if (el.hasAttribute('data-no-config')) return;
  el.addEventListener('input', function() {
    if (el.id === 'behavior-drag_modifier' && !validateDragModifier()) return;
    delete el._rejectedSplitText;
    el._splitRevision = (el._splitRevision || 0) + 1;
    autoSave(500);
  });
});
/* Troubleshooting */
(function() {
  if (!document.getElementById('troubleshooting-health')) return;
  var health = null;
  var files = null;
  var pending = {};
  var nextId = Date.now() * 1000;
  var prefix = 'settings.troubleshooting.';
  function send(action, extra) { window.ipc.postMessage(JSON.stringify(Object.assign({action: action}, extra || {}))); }
  function field(label, description, button, hint) {
    var descriptions = Array.isArray(description) ? description : [description];
    return '<div class="field"><div class="field-info"><div class="field-label">' + escHtml(label) + '</div>' +
      descriptions.filter(Boolean).map(function(text) { return '<div class="field-desc">' + escHtml(text) + '</div>'; }).join('') +
      (hint ? '<div class="field-desc troubleshooting-hint">' + escHtml(hint) + '</div>' : '') + '</div>' + (button || '') + '</div>';
  }
  function renderHealth() {
    if (!health) { document.getElementById('troubleshooting-health').innerHTML = field(t(prefix + 'loading'), '', ''); return; }
    var output = (health.rows || []).map(function(row) {
      var label = '', details = [], hint = '', button = '';
      switch (row.kind) {
        case 'config':
          label = t(prefix + 'config');
          details = [t(prefix + 'path', {path: row.path}), row.reason, row.line != null ? t(prefix + 'location', {line: row.line, column: row.column}) : '',
            row.recovered.length ? t(prefix + 'recovered', {fields: row.recovered.join(', ')}) : ''];
          hint = t(prefix + 'config_hint');
          button = '<button class="btn btn-sm" data-troubleshooting-action="reveal_config">' + escHtml(t(prefix + 'reveal_config')) + '</button>'; break;
        case 'warning': label = t(prefix + 'warning', {field: row.field}); details = [row.message]; hint = t(prefix + 'config_hint'); break;
        case 'unknown_keys': label = t(prefix + 'unknown_keys', {keys: row.keys.join(', ')}); hint = t(prefix + 'config_hint'); break;
        case 'reserved_hotkeys': label = t(prefix + 'reserved', {binds: row.binds.join(', ')}); hint = t(prefix + 'reserved_hint'); break;
        case 'keyboard_hook': label = t(prefix + 'hook'); hint = t(prefix + 'hook_hint'); break;
        case 'elevated_window': label = t(prefix + 'elevated', {executable: row.executable || t(prefix + 'unknown_executable')}); hint = t(prefix + 'elevated_hint'); break;
        case 'integrity': label = t(prefix + 'integrity'); hint = t(prefix + 'integrity_hint'); break;
        case 'watchdog_restart': label = t(prefix + 'watchdog'); hint = t(prefix + 'watchdog_hint'); break;
        case 'log_failure': label = t(prefix + 'log_failure'); details = [t(prefix + 'path', {path: row.path}), row.error]; hint = t(prefix + 'log_hint'); break;
        case 'update': label = t(prefix + 'update', {tag: row.tag}); hint = t(prefix + 'update_hint');
          button = '<button class="btn btn-sm" data-troubleshooting-action="releases">' + escHtml(t(prefix + 'releases')) + '</button>'; break;
      }
      return label ? field(label, details, button, hint) : '';
    }).join('');
    document.getElementById('troubleshooting-health').innerHTML = output || field(t(prefix + 'no_problems'), '', '');
  }
  function formatSize(size) {
    var units = ['bytes', 'kb', 'mb', 'gb', 'tb'], unit = 0;
    while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit++; }
    return t(prefix + 'size_' + units[unit], {value: size.toLocaleString(document.documentElement.lang, {maximumFractionDigits: 1})});
  }
  function renderFiles() {
    if (!files) { document.getElementById('troubleshooting-files').innerHTML = field(t(prefix + 'loading'), '', ''); return; }
    var output = files.ok ? files.files.map(function(file) {
      var date = file.modified == null ? t(prefix + 'unknown_time') : new Date(file.modified * 1000).toLocaleString(document.documentElement.lang);
      return field(file.name, t(prefix + 'file_details', {size: formatSize(file.size), modified: date}), '');
    }).join('') : field(t(prefix + 'list_failed'), files.error, '');
    document.getElementById('troubleshooting-files').innerHTML = output || field(t(prefix + 'no_files'), '', '');
  }
  window.lwmReceiveHealth = function(value) { health = value; renderHealth(); };
  window.lwmReceiveDiagnostics = function(value) { files = value; renderFiles(); };
  window.lwmReceiveSnapshot = function(result) {
    var resolve = pending[result.id];
    if (resolve) { delete pending[result.id]; resolve(result.ok ? {ok: true, path: result.path} : {ok: false, error: result.error}); }
    send('list_diagnostics');
  };
  window.lwmCreateSnapshot = function() {
    return new Promise(function(resolve) {
      var id = ++nextId;
      pending[id] = resolve;
      try { send('create_snapshot', {id: id}); }
      catch (error) { delete pending[id]; resolve({ok: false, error: String(error)}); }
    });
  };
  document.getElementById('troubleshooting-health').addEventListener('click', function(event) {
    var action = event.target.dataset.troubleshootingAction;
    if (action === 'reveal_config') send('reveal_config');
    if (action === 'releases') send('open_url', {url: 'https://github.com/jcardama/LeopardWM/releases'});
  });
  document.getElementById('troubleshooting-refresh').addEventListener('click', function() { send('list_diagnostics'); });
  document.getElementById('troubleshooting-reveal').addEventListener('click', function() { send('reveal_diagnostics'); });
  document.getElementById('troubleshooting-create').addEventListener('click', function() {
    var button = this, bar = document.getElementById('troubleshooting-status-bar');
    button.disabled = true;
    showInfoBar(bar, '', t(prefix + 'creating'));
    window.lwmCreateSnapshot().then(function(result) {
      button.disabled = false;
      showInfoBar(bar, result.ok ? 'success' : 'error', result.ok ? t(prefix + 'created', {path: result.path}) : t(prefix + 'create_failed', {error: result.error}));
    });
  });
  var report = document.querySelector('.nav-item[data-section="report"]');
  var reportButton = document.getElementById('troubleshooting-report');
  if (report) { reportButton.hidden = false; reportButton.addEventListener('click', function() { report.click(); }); }
  new MutationObserver(function() { renderHealth(); renderFiles(); }).observe(document.documentElement, {attributes: true, attributeFilter: ['lang']});
  renderHealth(); renderFiles(); send('request_health'); send('list_diagnostics');
})();
/* End Troubleshooting */

/* Search matching */
function searchEntries(entries, query) {
  var words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  var phrase = words.join(' ');
  var tokens = query.toLowerCase().split(/[+\s]+/).filter(Boolean);
  var keysFirst = query.indexOf('+') !== -1;
  /* Lower ranks sort first: -1 page name start or whole page heading, 0 name
     start, 1 word start, 2 all words in the name, 3 exact key combination,
     4 other key match, 5 description. */
  var NONE = 9;
  function textRank(entry) {
    var name = entry.name.toLowerCase(), desc = entry.desc.toLowerCase();
    function inName(word) { return name.indexOf(word) !== -1; }
    if (entry.isPage && desc === phrase) return -1;
    if (!words.every(function(word) { return inName(word) || desc.indexOf(word) !== -1; })) return NONE;
    for (var i = name.indexOf(phrase); i !== -1; i = name.indexOf(phrase, i + 1)) {
      if (i === 0) return entry.isPage ? -1 : 0;
      if (/[\s\-\/(（]/.test(name.charAt(i - 1))) return 1;
    }
    return words.every(inName) ? 2 : 5;
  }
  function keyRank(combo) {
    var keys = combo.toLowerCase().split('+').map(function(key) { return key.trim(); }).filter(Boolean);
    var count = keys.length, last = tokens.length - 1;
    if (last < 0) return NONE;
    for (var i = 0; i < last; i++) {
      var at = keys.indexOf(tokens[i]);
      if (at === -1) return NONE;
      keys.splice(at, 1);
    }
    if (keys.indexOf(tokens[last]) !== -1) return tokens.length === count ? 3 : 4;
    return keys.some(function(key) { return key.indexOf(tokens[last]) === 0; }) ? 4 : NONE;
  }
  return entries.map(function(entry, order) {
    var key = Math.min.apply(null, [NONE].concat(entry.combos.map(keyRank)));
    var rank = keysFirst && key !== NONE ? key - NONE : Math.min(textRank(entry), key);
    return {entry: entry, rank: rank, order: order};
  }).filter(function(hit) { return hit.rank !== NONE; })
    .sort(function(a, b) { return a.rank - b.rank || a.order - b.order; })
    .map(function(hit) { return hit.entry; });
}
/* End search matching */

/* ── Settings search ─────────────────────────────────────────────── */
/* Read from the live page for each query, so there is no second list of settings. */
function searchIndex() {
  var entries = [];
  document.querySelectorAll('.section').forEach(function(section) {
    var name = section.id.slice(4);
    var nav = document.querySelector('.nav-item[data-section="' + name + '"]');
    var page = nav.querySelector('span').textContent;
    var icon = nav.querySelector('.nav-icon').outerHTML.replace('<svg', '<svg aria-hidden="true"');
    var commands = Object.create(null);
    function add(row, label, shown, desc) {
      var entry = {id: entries.length, section: name, page: page, icon: icon, row: row, name: label, shown: shown, desc: desc, combos: []};
      entries.push(entry);
      return entry;
    }
    var title = section.querySelector('.section-title'), titleText = title.textContent.trim();
    var own = add(title, page, page, titleText === page ? '' : titleText);
    own.page = t('settings.search.page');
    own.isPage = true;
    section.querySelectorAll('.field, .section-subtitle, tr[data-cmd], tr[data-special]').forEach(function(row) {
      if (row.tagName === 'TR') {
        var cmd = row.dataset.cmd, id = cmd || row.dataset.special;
        var shown = row.querySelector('.hk-cmd-label').textContent;
        var entry = commands[id] || (commands[id] = add(row, cmd ? cmdLabel(cmd) : shown, shown, ''));
        var combo = row.querySelector('.hk-key').value.trim();
        if (combo) entry.combos.push(combo);
        return;
      }
      if (row.closest('[hidden]')) return;
      if (row.classList.contains('field')) {
        /* Start with Windows is outside autosave (registry-backed) but is still a setting. */
        if (!row.querySelector('input:not([data-no-config]), .combobox:not([data-no-config]), #startup-auto_start')) return;
        var label = row.querySelector('.field-label').textContent.trim();
        var desc = row.querySelector('.field-desc');
        add(row, label, label, desc ? desc.textContent : '');
      } else {
        var heading = row.textContent.trim(), next = row.nextElementSibling;
        add(row, heading, heading, next && next.classList.contains('section-desc') ? next.textContent : '');
      }
    });
  });
  return entries;
}

function searchOptionMarkup(entry) {
  var keys = entry.combos.map(function(combo) {
    return '<span class="key-combo" role="img" aria-label="' + escHtml(combo) + '">' + combo.split('+').map(function(key) {
      return '<span class="key-cap">' + escHtml(key.trim()) + '</span>';
    }).join('') + '</span>';
  }).join('');
  return '<div class="nav-search-option" role="option" id="nav-search-option-' + entry.id + '">' + entry.icon +
    '<div class="nav-search-text"><div class="nav-search-name">' + escHtml(entry.shown) + '</div>' +
    '<div class="nav-search-meta"><div class="nav-search-page">' + escHtml(entry.page) + '</div>' +
    (keys ? '<div class="nav-search-keys">' + keys + '</div>' : '') + '</div></div></div>';
}

(function() {
  var input = document.getElementById('nav-search');
  if (!input) return;
  var box = input.closest('.nav-search');
  var clear = box.querySelector('.nav-search-clear');
  var popup = box.querySelector('.nav-search-popup');
  var list = document.getElementById('nav-search-list');
  var status = box.querySelector('.nav-search-empty');
  var hits = [], current = 0, highlighted = null, highlightTimer = null;

  function place() {
    var rect = input.getBoundingClientRect();
    popup.style.left = rect.left + 'px';
    popup.style.top = (rect.bottom + 4) + 'px';
    popup.style.maxWidth = (window.innerWidth - rect.left - 8) + 'px';
    popup.style.maxHeight = Math.min(374, window.innerHeight - rect.bottom - 12) + 'px';
  }
  function close() {
    hits = [];
    box.classList.remove('open');
    list.innerHTML = '';
    status.innerHTML = '';
    input.setAttribute('aria-expanded', 'false');
    input.removeAttribute('aria-activedescendant');
  }
  function select(index) {
    current = Math.max(0, Math.min(hits.length - 1, index));
    Array.from(list.children).forEach(function(option, i) {
      option.classList.toggle('current', i === current);
      option.setAttribute('aria-selected', String(i === current));
    });
    input.setAttribute('aria-activedescendant', list.children[current].id);
    list.children[current].scrollIntoView({block: 'nearest'});
  }
  function search() {
    box.classList.toggle('has-text', input.value !== '');
    if (!input.value.trim()) { close(); return; }
    hits = searchEntries(searchIndex(), input.value);
    list.innerHTML = hits.map(searchOptionMarkup).join('');
    status.innerHTML = hits.length ? '' : '<span data-i18n="settings.search.no_results">' + escHtml(t('settings.search.no_results')) + '</span>';
    input.setAttribute('aria-expanded', String(hits.length > 0));
    input.removeAttribute('aria-activedescendant');
    box.classList.add('open');
    place();
    list.querySelectorAll('.nav-search-name').forEach(function(title, i) {
      if (hits[i].shown !== hits[i].name || title.scrollWidth > title.clientWidth) title.title = hits[i].name;
    });
    popup.scrollTop = 0;
    if (hits.length) select(0);
  }
  function reopen() { if (!box.classList.contains('open')) search(); }
  function identity(entry) { return entry.row.dataset.cmd || entry.row.dataset.special || entry.row; }
  /* A config reload or a language change leaves the open list with old names and keys. */
  function refresh() {
    if (!box.classList.contains('open')) return;
    var selected = hits[current];
    search();
    if (!selected) return;
    var index = hits.findIndex(function(entry) { return identity(entry) === identity(selected); });
    if (index > 0) select(index);
  }
  function highlight(row) {
    clearTimeout(highlightTimer);
    if (highlighted) highlighted.classList.remove('search-hit');
    void row.offsetWidth; /* a reflow restarts the fade on the same row */
    row.classList.add('search-hit');
    highlighted = row;
    highlightTimer = setTimeout(function() { row.classList.remove('search-hit'); }, 2000);
  }
  function openResult(entry) {
    input.value = '';
    search();
    showSection(entry.section);
    var row = entry.row;
    if (row.hidden) document.querySelector('#hotkeys-body .hk-group[data-category="' + row.dataset.category + '"] button').click();
    /* The row takes focus, not its control: an Enter reaching a recorder would start recording. */
    row.tabIndex = -1;
    row.focus({preventScroll: true});
    row.scrollIntoView({block: 'center'});
    highlight(row);
  }

  input.addEventListener('input', function(e) { if (!e.isComposing) search(); });
  input.addEventListener('compositionend', search);
  input.addEventListener('focus', function() { closePopups(); reopen(); });
  input.addEventListener('click', reopen);
  input.addEventListener('blur', close);
  input.addEventListener('keydown', function(e) {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === 'Escape') { e.preventDefault(); input.value = ''; search(); }
    else if (e.key === 'Tab') close();
    else if (e.key === 'Enter') { e.preventDefault(); if (!e.repeat && hits.length) openResult(hits[current]); }
    else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && hits.length) {
      e.preventDefault();
      select(current + (e.key === 'ArrowDown' ? 1 : -1));
    }
  });
  clear.addEventListener('mousedown', function(e) { e.preventDefault(); });
  clear.addEventListener('click', function() { input.value = ''; search(); input.focus(); });
  popup.addEventListener('mousedown', function(e) { e.preventDefault(); });
  list.addEventListener('click', function(e) {
    var option = e.target.closest('[role="option"]');
    if (option) openResult(hits[Array.from(list.children).indexOf(option)]);
  });
  window.addEventListener('resize', place);
  var observer = new MutationObserver(refresh);
  observer.observe(document.getElementById('hotkeys-body'), {childList: true});
  observer.observe(document.documentElement, {attributes: true, attributeFilter: ['lang']});
  /* keyCode, so the shortcut also works on layouts whose F key types another letter. */
  document.addEventListener('keydown', function(e) {
    if (activeRecorder || !e.ctrlKey || e.altKey || e.shiftKey || e.metaKey || e.keyCode !== 70) return;
    e.preventDefault();
    input.focus();
    input.select();
  });
})();
</script>
</body>
</html>
"##;

pub(super) fn tray_config_script(
    config: &crate::config::Config,
) -> Result<String, serde_json::Error> {
    Ok(format!(
        "applyTrayConfig({});",
        serde_json::to_string(config)?
    ))
}

pub(super) fn reload_config_script(
    config: &crate::config::Config,
) -> Result<String, serde_json::Error> {
    Ok(format!(
        "applyReloadConfig({});",
        serde_json::to_string(config)?
    ))
}

#[cfg(test)]
mod tests {
    use super::SETTINGS_HTML;

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn report_draft_restores_and_required_fields_gate_submit() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let script = r#"
const assert = require('assert');
const html = require('fs').readFileSync(0, 'utf8');
const start = html.indexOf('/* ── Report an Issue ── */');
const end = html.indexOf('/* ── Auto-save', start);
assert(start >= 0 && end > start);
assert.match(html, /<div id="report-status" role="status"><div class="info-bar" id="report-status-bar" hidden>/);
const els = {};
function node() { const classes = new Set(); return {value:'', textContent:'', disabled:false, hidden:false, dataset:{},
  classList:{add(...names){names.forEach(name => classes.add(name));}, remove(...names){names.forEach(name => classes.delete(name));}, contains(name){return classes.has(name);}},
  listeners:{}, addEventListener(event, callback) { this.listeners[event] = callback; },
  setAttribute(name, value) { this[name] = value; }, getAttribute(name) { return this[name] || null; },
  removeAttribute(name) { delete this[name]; }, closest() { return null; },
  scrolled:0, scrollIntoView() { this.scrolled++; },
  dispatchEvent(event) { this.listeners[event.type]?.call(this, event); }}; }
function el(id) { return els[id] ||= node(); }
function combo(id, values) {
  const cb = el(id), trigger = node(), text = node(), popup = node();
  trigger.id = id + '-trigger';
  const options = values.map(value => Object.assign(node(), {dataset:{value}, textContent:value}));
  cb.dataset.value = values[0]; cb.dataset.noConfig = '';
  cb.querySelector = selector => ({'.combobox-trigger':trigger, '.combobox-text':text, '.combobox-popup':popup})[selector];
  cb.querySelectorAll = () => options;
  popup.contains = opt => options.includes(opt);
  options.forEach(opt => opt.closest = () => opt);
  return {cb, options, popup};
}
const category = combo('report-category', ['', 'Focus', 'Settings']);
const regression = combo('report-regression', ['Not sure', 'Yes', 'No']);
const iconPath = {setAttribute(name, value) { this[name] = value; }};
const icon = {setAttribute(name, value) { this[name] = value; }, querySelector() { return iconPath; }};
const bar = el('report-status-bar'); bar.hidden = true;
bar.querySelector = selector => selector === '.info-bar-icon' ? icon : el('report-status-text');
const sources = {};
for (const id of ['hc-info-bar', 'hotkey-warn-bar']) {
  const source = html.slice(html.indexOf('id="' + id + '"'));
  const viewBox = source.match(/viewBox="([^"]+)"/)[1], path = source.match(/<path d="([^"]+)"/)[1];
  sources[id] = {getAttribute: () => viewBox, querySelector: () => ({getAttribute: () => path})};
}
global.document = {getElementById: el, querySelector: selector => sources[selector.split(' ')[0].slice(1)]};
eval(html.slice(html.indexOf('function showInfoBar('), start));
let saves = 0; global.autoSave = () => saves++;
const comboStart = html.indexOf('function closeCombobox(');
eval(html.slice(comboStart, html.indexOf("document.querySelectorAll('.combobox').forEach", comboStart)));
eval(html.slice(html.indexOf('function cbVal('), html.indexOf('function hexToInput(')));
initCombobox(category.cb); initCombobox(regression.cb);
const messages = [];
global.window = {_reportDraft:{title:'Saved title', actual:'Saved details', category:'Focus', regression:'Yes'},
  _version:'1', _windowsVersion:'Windows', ipc:{postMessage(message){messages.push(JSON.parse(message));}}, addEventListener(){}};
global.t = key => key;
eval(html.slice(start, end));
assert.equal(el('report-title').value, 'Saved title');
assert.equal(el('report-actual').value, 'Saved details');
assert.equal(cbVal('report-category'), 'Focus');
assert.equal(cbVal('report-regression'), 'Yes');
assert.equal(el('report-submit').disabled, false);
el('report-title').value = '   '; el('report-title').listeners.input();
assert.equal(el('report-submit').disabled, true);
el('report-title').value = 'Title'; el('report-title').listeners.input();
el('report-actual').value = ''; el('report-actual').listeners.input();
assert.equal(el('report-submit').disabled, true);
el('report-actual').value = 'Details'; el('report-actual').listeners.input();
assert.equal(el('report-submit').disabled, false);
assert.equal(messages.at(-1).action, 'report_draft');
assert.equal(messages.at(-1).draft.actual, 'Details');
category.popup.listeners.click({target:category.options[2], stopPropagation(){}});
assert.equal(messages.at(-1).draft.category, 'Settings');
regression.popup.listeners.click({target:regression.options[2], stopPropagation(){}});
assert.equal(messages.at(-1).draft.regression, 'No');
assert.equal(saves, 0);
window.reportStatus({file:'snapshot'}); assert(bar.classList.contains('success'));
assert(bar.scrolled > 0, 'the report result must scroll into view');
const successGlyph = iconPath.d;
window.reportStatus({file:'snapshot', error:'reveal'}); assert(bar.classList.contains('warning'));
window.reportStatus({error:'snapshot'}); assert(bar.classList.contains('error'));
assert.notEqual(iconPath.d, successGlyph);
assert.equal(el('report-status').hidden, false);
el('report-clear').listeners.click();
assert.equal(bar.hidden, true);
assert.equal(el('report-status').hidden, false);
assert.equal(messages.at(-1).draft.category, '');
assert.equal(messages.at(-1).draft.regression, 'Not sure');
"#;
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(SETTINGS_HTML.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn combobox_keyboard_navigation_uses_selection_click_path() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let script = r#"
const assert = require('assert');
const html = require('fs').readFileSync(0, 'utf8');
function node() {
  const classes = new Set(), listeners = {};
  return {dataset:{}, attrs:{}, style:{}, textContent:'', disabled:false,
    classList:{add(c){classes.add(c)}, remove(c){classes.delete(c)}, contains(c){return classes.has(c)}, toggle(c){classes.has(c) ? classes.delete(c) : classes.add(c)}},
    setAttribute(k,v){this.attrs[k]=v}, getAttribute(k){return this.attrs[k] || null}, removeAttribute(k){delete this.attrs[k]}, closest(){return null}, addEventListener(k,fn){(listeners[k] ||= []).push(fn)},
    emit(type, event={}){event.type=type; event.target ||= this; event.preventDefault ||= () => {}; event.stopPropagation ||= () => {}; for(const fn of listeners[type] || []) fn.call(this,event)},
    focus(){document.activeElement=this}, click(){this.emit('click')},
    getBoundingClientRect(){return {width:100,left:10,right:110,top:10,bottom:42}}};
}
const cb=node(), trigger=node(), popup=node(), text=node();
const options=['one','two','three'].map(value => Object.assign(node(), {dataset:{value},textContent:value}));
options[0].classList.add('selected'); cb.dataset.value='one'; cb.dataset.noConfig='';
cb.querySelector = s => ({'.combobox-trigger':trigger,'.combobox-popup':popup,'.combobox-text':text})[s];
cb.querySelectorAll = () => options;
popup.contains = opt => options.includes(opt);
let extra=0, changes=0, saves=0;
options.forEach(opt => { opt.closest=()=>opt; opt.addEventListener('click',()=>extra++); opt.click=()=>{opt.emit('click'); popup.emit('click',{target:opt})}; });
cb.dispatchEvent=()=>changes++;
global.document={activeElement:null,querySelectorAll:()=>[],getElementById:id=>id==='combo'?cb:null};
global.window={innerWidth:1000,innerHeight:800}; global.autoSave=()=>saves++;
let start=html.indexOf('function closeCombobox('); if(start<0) start=html.indexOf('function initCombobox(');
const end=html.indexOf("document.querySelectorAll('.combobox').forEach",start);
assert(start>=0 && end>start); eval(html.slice(start,end)); initCombobox(cb);
eval(html.slice(html.indexOf('function setCb('), html.indexOf('function hexToInput(')));
setCb('combo','two'); assert.equal(options[0].attrs['aria-selected'],'false'); assert.equal(options[1].attrs['aria-selected'],'true');
setCb('combo','one');
assert.equal(popup.attrs.role,'listbox'); assert.equal(trigger.attrs['aria-haspopup'],'listbox');
trigger.emit('keydown',{key:'ArrowDown'}); assert.equal(trigger.attrs['aria-expanded'],'true'); assert.equal(document.activeElement,options[0]);
popup.emit('keydown',{key:'ArrowDown'}); assert.equal(document.activeElement,options[1]);
popup.emit('keydown',{key:'Enter'}); assert.equal(cb.dataset.value,'two'); assert.equal(extra,1); assert.equal(changes,1); assert.equal(saves,0);
assert.equal(options[0].attrs['aria-selected'],'false'); assert.equal(options[1].attrs['aria-selected'],'true'); assert.equal(trigger.attrs['aria-expanded'],'false'); assert.equal(document.activeElement,trigger);
trigger.emit('keydown',{key:'ArrowUp'}); assert.equal(document.activeElement,options[1]);
popup.emit('keydown',{key:'End'}); popup.emit('keydown',{key:' '}); assert.equal(cb.dataset.value,'three'); assert.equal(extra,2); assert.equal(changes,2);
trigger.emit('keydown',{key:' '}); popup.emit('keydown',{key:'Escape'}); assert.equal(trigger.attrs['aria-expanded'],'false'); assert.equal(document.activeElement,trigger);
trigger.focus(); trigger.click(); let prevented=false;
trigger.emit('keydown',{key:'Escape',preventDefault(){prevented=true}}); assert(prevented); assert.equal(trigger.attrs['aria-expanded'],'false'); assert.equal(document.activeElement,trigger);
prevented=false; trigger.emit('keydown',{key:'Escape',preventDefault(){prevented=true}}); assert.equal(prevented,false);
trigger.click(); trigger.emit('keydown',{key:'Tab',preventDefault(){prevented=true}}); assert.equal(prevented,false); assert.equal(trigger.attrs['aria-expanded'],'false');
for (const key of ['Enter',' ']) {
  trigger.emit('keydown',{key,repeat:true}); assert.equal(trigger.attrs['aria-expanded'],'false');
  trigger.emit('keydown',{key}); assert.equal(trigger.attrs['aria-expanded'],'true');
  const before=changes; popup.emit('keydown',{key,repeat:true}); assert.equal(changes,before); assert.equal(trigger.attrs['aria-expanded'],'true');
  popup.emit('keydown',{key:'Escape'});
}
function checkName(triggerLabel, comboLabel, fieldLabel, attr, expected) {
  const c=node(), t=node(), p=node();
  if (triggerLabel) t.setAttribute('aria-labelledby',triggerLabel);
  if (comboLabel) c.setAttribute('aria-label',comboLabel);
  c.closest=()=>fieldLabel ? {querySelector:()=>({textContent:fieldLabel})} : null;
  c.querySelector=s=>s==='.combobox-trigger'?t:p; c.querySelectorAll=()=>[];
  initCombobox(c);
  if (!expected) assert(t.id);
  assert.equal(p.attrs[attr], expected || t.id);
}
checkName('report-label report-value','combo label','field label','aria-labelledby','report-label report-value');
checkName(null,'combo label','field label','aria-label','combo label');
checkName(null,null,'field label','aria-label','field label');
checkName(null,null,null,'aria-labelledby');
trigger.disabled=true; trigger.emit('keydown',{key:'ArrowDown'}); assert.equal(trigger.attrs['aria-expanded'],'false');
"#;
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(SETTINGS_HTML.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn troubleshooting_renders_safely_and_routes_snapshot_results() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let payload = serde_json::json!({
            "page": SETTINGS_HTML,
            "english": serde_json::from_str::<serde_json::Value>(&crate::locale::page_json("en")).unwrap(),
            "chinese": serde_json::from_str::<serde_json::Value>(&crate::locale::page_json("zh-CN")).unwrap(),
        });
        let mut child = Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/settings/troubleshooting.test.js"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required for the Settings JavaScript test");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn settings_search_matches_and_ranks_entries() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let payload = serde_json::json!({ "page": SETTINGS_HTML });
        let mut child = Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/settings/search.test.js"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required for the Settings JavaScript test");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn translations_render_literally_in_settings_and_switch_live() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let payload = serde_json::json!({
            "page": SETTINGS_HTML,
            "hotkeyCatalog": leopardwm_ipc::hotkeys::hotkey_catalog(),
            "hotkeyCategories": leopardwm_ipc::hotkeys::hotkey_categories(),
            "languages": serde_json::from_str::<serde_json::Value>(&crate::locale::languages_json()).unwrap(),
            "english": serde_json::from_str::<serde_json::Value>(&crate::locale::page_json("en")).unwrap(),
            "chinese": serde_json::from_str::<serde_json::Value>(&crate::locale::page_json("zh-CN")).unwrap(),
        });
        let mut child = Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/settings/locale.test.js"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required for the Settings JavaScript test");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn settings_save_preserves_untouched_hotkey_aliases() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let script = r#"
const assert = require('assert');
const payload = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const html = payload.html;
function section(start, end) {
  const a = html.indexOf(start), b = html.indexOf(end, a);
  assert(a >= 0 && b > a);
  return html.slice(a, b);
}
const rows = [];
const tbody = { appendChild(row) { rows.push(row); }, set innerHTML(_) { rows.length = 0; } };
const controls = {};
global.document = {
  getElementById(id) { return id === 'hotkeys-body' ? tbody : (controls[id] ||= {value:'', dataset:{}, querySelectorAll: () => [], querySelector: () => ({textContent:''})}); },
  querySelectorAll(selector) { return selector === '#hotkeys-body tr[data-cmd]' ? rows.filter(row => row.dataset.cmd) : []; },
  querySelector() { return null; },
  createElement() {
    const classes = new Set(), listeners = {};
    const input = {value:'', dataset:{}, classList:{add: v => classes.add(v), remove: v => classes.delete(v), contains: v => classes.has(v)},
      addEventListener(type, fn) { listeners[type] = fn; }, emit(type, event) { listeners[type](event); }};
    const note = {textContent:''}, button = {addEventListener(){}};
    const row = {dataset:{}, set innerHTML(markup) {
      const match = markup.match(/class="hk-key(?: hk-record)?" value="([^"]*)"/);
      if (match) input.value = match[1];
    }, querySelector(selector) { return selector === '.hk-key' ? input : selector === '.hk-dup-note' ? note : button; }};
    input.closest = () => row;
    return row;
  }
};
global.window = {_hotkeyCatalog:payload.hotkeyCatalog, _hotkeyCategories:payload.hotkeyCategories, ipc:{postMessage(){}}};
global.t = key => key;
global.escAttr = global.escHtml = s => String(s || '');
global.wrapAllInputs = global.autoSave = () => {};
eval(section('var HOTKEY_CATALOG =', 'function cmdLabel('));
eval(section('var KEY_SYMBOLS =', 'function addHotkeyRow('));
global.cmdLabel = global.cmdShortLabel = cmd => cmd;
global.resetIcon = '';
eval(section('function addHotkeyRow(', 'function escHtml('));
eval(section('function defaultKeyForCmd(', 'function renderFailedHotkeys('));
eval(section('function addHotkeyGroup(', 'function resetHotkeys()'));
eval(section('function hotkeyRowKey(', 'function readRules()'));
eval(section('function readConfig(', 'function readWorkspaceNames()'));
global.readPresets = () => [0.5];
global.lastValidDefaultWidthPreset = 1;
global.lastValidSecondaryWidthPreset = null;
global.lastValidWidthPresets = [0.5];
global.num = () => 0; global.val = () => ''; global.checked = () => false;
eval(section('function cbVal(', 'function hexToInput('));
global.inputToHex = () => ''; global.readWorkspaceRows = global.readRules = global.readWorkspaceNames = () => [];
global.readRowSplit = () => ['100%']; global.gestureCaptureSecs = 0; global.configSnapshot = {};
const bindings = {'Ctrl+Alt+Bracket_Left':'focus_left', 'Ctrl+Alt+[':'focus_right'};
const failures = [];
function check(name, fn) { try { fn(); } catch (e) { failures.push(name + ': ' + e.message); } }
function mergedBindings(user) {
  const commands = new Set([...Object.values(user), 'move_window_left']);
  const merged = Object.fromEntries(Object.entries(DEFAULT_HOTKEYS).filter(([, cmd]) => !commands.has(cmd)));
  return Object.assign(merged, user);
}
for (const spelling of ['Ctrl+Alt+Bracket_Left', 'ctrl+alt+Bracket_Left',
  'Control+Alt+bracket_left', ' Ctrl + Alt + [ ', 'Alt+Ctrl+[']) {
  loadHotkeysSorted(mergedBindings({[spelling]:'focus_left'}), 'Ctrl+Alt', []);
  check('occupied default ' + spelling, () => {
    const saved = readConfig().hotkeys;
    assert.equal(saved[spelling], 'focus_left');
    assert(!Object.values(saved).includes('move_window_left'));
    assert.deepStrictEqual(saved.disabled, []);
  });
}
for (const spelling of ['rctrl+lshift+Bracket_Left', ' LAlt + H ', 'RWin+LShift+[', 'lctrl+ralt+h']) {
  const user = {[spelling]:'focus_left'};
  const commands = new Set(Object.values(user));
  const merged = Object.assign(
    Object.fromEntries(Object.entries(DEFAULT_HOTKEYS).filter(([, cmd]) => !commands.has(cmd))),
    user
  );
  loadHotkeysSorted(merged, 'Ctrl+Alt', []);
  check('non-occupying side-specific ' + spelling, () => {
    const saved = readConfig().hotkeys;
    assert.equal(saved[spelling], 'focus_left');
    assert.equal(rows.find(row => row.dataset.cmd === 'focus_left').querySelector('.hk-key').value, humanizeKey(spelling));
    assert(Object.values(saved).includes('move_window_left'));
    assert.deepStrictEqual(saved.disabled, []);
  });
}
check('side-specific normalizeCombo and recorder stay generic', () => {
  assert.equal(normalizeCombo('Alt+H'), normalizeCombo('lalt+h'));
  assert.equal(normalizeCombo('Alt+RAlt+H'), normalizeCombo('lalt+ralt+h'));
  assert.equal(normalizeCombo('Ctrl+LCtrl+H'), normalizeCombo('lctrl+h'));
  assert.equal(normalizeCombo('Ctrl+LCtrl+RCtrl+H'), normalizeCombo('lctrl+rctrl+h'));
  assert.notEqual(normalizeCombo('Ctrl+H'), normalizeCombo('LCtrl+H'));
  assert.notEqual(normalizeCombo('Alt+H'), normalizeCombo('RAlt+H'));
  assert.notEqual(normalizeCombo('Shift+H'), normalizeCombo('RShift+H'));
  assert.notEqual(normalizeCombo('Win+H'), normalizeCombo('LWin+H'));
  loadHotkeysSorted(mergedBindings({'Alt+H':'focus_left', 'lalt+h':'focus_right', 'Ctrl+J':'focus_up', 'LCtrl+J':'focus_down'}), 'Ctrl+Alt', []);
  assert(rows.find(row => row.dataset.cmd === 'focus_left').querySelector('.hk-dup-note').textContent.length > 0);
  assert.equal(rows.find(row => row.dataset.cmd === 'focus_up').querySelector('.hk-dup-note').textContent, '');
  assert.deepStrictEqual(chordParts({ctrl:true, alt:true, win:true, shift:true}), ['Ctrl', 'Alt', 'Win', 'Shift']);
});
loadHotkeysSorted(DEFAULT_HOTKEYS, 'Ctrl+Alt', []);
check('full defaults', () => {
  assert(!rows.some(row => row.dataset.implicit));
  assert.deepStrictEqual(readConfig().hotkeys, {...DEFAULT_HOTKEYS, scroll_modifier:'Ctrl+Alt', disabled:[]});
});
loadHotkeysSorted(mergedBindings(bindings), 'Ctrl+Alt', []);
const left = rows.find(row => row.dataset.cmd === 'focus_left').querySelector('.hk-key');
check('alias collision', () => {
  const saved = readConfig().hotkeys;
  assert.equal(saved['Ctrl+Alt+Bracket_Left'], 'focus_left');
  assert.equal(saved['Ctrl+Alt+['], 'focus_right');
  assert(!Object.values(saved).includes('move_window_left'));
  assert.deepStrictEqual(saved.disabled, []);
});
left.emit('mousedown', {button:0});
check('autosave while recording', () => {
  const saved = readConfig().hotkeys;
  assert.equal(saved['Ctrl+Alt+Bracket_Left'], 'focus_left');
  assert(!saved.disabled.includes('focus_left'));
});
onRecordedChord('Ctrl+Alt+H');
check('changed recording', () => {
  const saved = readConfig().hotkeys;
  assert.equal(saved['Ctrl+Alt+H'], 'focus_left');
  assert.equal(saved['Ctrl+Alt+['], 'focus_right');
  assert(!Object.hasOwn(saved, 'Ctrl+Alt+Bracket_Left'));
});
loadHotkeysSorted(mergedBindings({'Ctrl+Alt+Bracket_Left':'focus_left'}), 'Ctrl+Alt', []);
const same = rows.find(row => row.dataset.cmd === 'focus_left').querySelector('.hk-key');
same.emit('mousedown', {button:0});
onRecordedChord('Ctrl+Alt+[');
check('same chord recording', () => {
  const saved = readConfig().hotkeys;
  assert.equal(saved['Ctrl+Alt+['], 'focus_left');
  assert(!Object.hasOwn(saved, 'Ctrl+Alt+Bracket_Left'));
});
function implicitRow() {
  loadHotkeysSorted(mergedBindings({'Ctrl+Alt+Bracket_Left':'focus_left'}), 'Ctrl+Alt', []);
  return rows.find(row => row.dataset.cmd === 'move_window_left');
}
let implicit = implicitRow();
let implicitInput = implicit.querySelector('.hk-key');
implicitInput.emit('mousedown', {button:0});
implicitInput.emit('keydown', {code:'Backspace', preventDefault(){}});
check('cleared implicit default', () => assert(readConfig().hotkeys.disabled.includes('move_window_left')));
implicit = implicitRow();
resetHotkeyRow(implicit);
check('reset implicit default', () => assert.equal(readConfig().hotkeys['Ctrl+Alt+['], 'move_window_left'));
implicit = implicitRow();
implicitInput = implicit.querySelector('.hk-key');
implicitInput.emit('mousedown', {button:0});
onRecordedChord('Ctrl+Alt+F24');
check('recorded implicit default', () => assert.equal(readConfig().hotkeys['Ctrl+Alt+F24'], 'move_window_left'));
assert.deepStrictEqual(failures, []);
const loaded = payload.migrated.hotkeys;
const {disabled, scroll_modifier, ...loadedBindings} = loaded;
loadHotkeysSorted(loadedBindings, scroll_modifier, disabled);
global.configSnapshot = payload.migrated;
global.num = id => id === 'layout-gap' ? 37 : 0;
setCb('cb-overview-layout', payload.migrated.overview.layout);
const saved = readConfig();
assert.strictEqual(saved.layout.gap, 37);
for (const key of ['layout', 'zoom', 'backdrop_color', 'all_monitors', 'background_opacity']) {
  assert.notStrictEqual(saved.overview[key], undefined);
  assert.strictEqual(saved.overview[key], payload.migrated.overview[key]);
}
for (const id of ['cycle_width_up', 'cycle_width_down']) {
  assert.strictEqual(saved.hotkeys.disabled.filter(value => value === id).length, 1);
  assert(!Object.values(saved.hotkeys).includes(id));
}
process.stdout.write(JSON.stringify(saved.hotkeys));
"#;
        let migrated = crate::tests::parse_hotkey_test_config(
            "[hotkeys]\ndisabled = [\"resize_grow\", \"resize_shrink\"]\n\n[overview]\nlayout = \"strip\"\nzoom = 0.35\nbackdrop_color = \"112233\"\nall_monitors = true\nbackground_opacity = 120\n",
        );
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({
            "html": SETTINGS_HTML,
            "hotkeyCatalog": leopardwm_ipc::hotkeys::hotkey_catalog(),
            "hotkeyCategories": leopardwm_ipc::hotkeys::hotkey_categories(),
            "migrated": &migrated,
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let saved: crate::config::HotkeyConfig = serde_json::from_slice(&output.stdout).unwrap();
        let reloaded = crate::tests::parse_hotkey_test_config(&format!(
            "[hotkeys]\n{}",
            toml::to_string(&saved).unwrap()
        ));
        let effective = |config: &crate::config::HotkeyConfig| {
            crate::hotkey_resolution::resolve_hotkeys(config)
                .bindings
                .into_iter()
                .filter(|binding| binding.executable)
                .map(|binding| (binding.binding, binding.action_id))
                .collect::<Vec<_>>()
        };
        assert_eq!(effective(&reloaded.hotkeys), effective(&migrated.hotkeys));
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn tray_changes_survive_the_next_settings_save() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let script = r#"
const assert = require('assert');
const payload = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const html = payload.html;
function section(start, end) {
  const a = html.indexOf(start), b = html.indexOf(end, a);
  assert(a >= 0 && b > a, 'missing Settings function: ' + start);
  return html.slice(a, b);
}
const elements = {};
const workspaceSplit = { value: '50%, 50%' };
const workspaceInput = { value: '1' };
const workspaceRow = { querySelector(selector) { return selector === '.ws-row-split' ? workspaceSplit : workspaceInput; } };
global.document = { getElementById(id) {
  return elements[id] ||= { value: '', checked: false, dataset: {},
    querySelectorAll() { return []; }, querySelector() { return { textContent: '' }; } };
}, querySelectorAll(selector) { return selector === '#workspace-rows-body tr' ? [workspaceRow] : []; } };
global.window = { _initConfig: { behavior: { check_for_updates: true } } };
global.autoSave = () => { throw Error('tray push must not save'); };
eval(section('function val(id)', 'var selectedWidthPresetRow'));
eval(section('function checked(id)', 'function hexToInput(hex)'));
eval(section('function hexToInput(hex)', 'function applyTrayConfig('));
eval(section('function applyTrayConfig(', '/* ── Init'));
eval(section('function parseWorkspaceInput(', 'function escAttr('));
eval(section('function readConfig(', 'function readWorkspaceNames()'));
global.readPresets = () => [0.5];
global.lastValidDefaultWidthPreset = 1;
global.lastValidSecondaryWidthPreset = null;
global.lastValidWidthPresets = [0.5];
global.readRules = global.readWorkspaceNames = global.readDisabledHotkeys = () => [];
global.readHotkeys = () => ({});
global.readDragModifier = () => 'none';
global.readScrollModifier = () => 'none';
global.gestureCaptureSecs = 0;
document.getElementById('layout-gap').value = '37';
document.getElementById('layout-rows-split').value = '25%, 75%';
document.getElementById('layout-rows-split')._lastValidSplit = ['25%', '75%'];
document.getElementById('layout-rows-split')._lastSplitText = '25%, 75%';
document.getElementById('cb-layout-centering_mode').dataset.value = 'center';
document.getElementById('cb-layout-center_columns').dataset.value = 'off';
document.getElementById('behavior-focus_new_windows').checked = true;
document.getElementById('cb-behavior-focus_lock_modifier').dataset.value = 'Alt';
document.getElementById('cb-behavior-taskbar_buttons').dataset.value = 'hide_offscreen';
document.getElementById('cb-behavior-new_window_placement').dataset.value = 'new_column';
const cfg = { layout: { centering_mode: 'on_overflow', center_columns: 'fit' },
  appearance: { active_border: true }, behavior: { focus_new_windows: false,
  focus_follows_mouse: true, keep_awake: true, focus_lock_modifier: 'F13', taskbar_buttons: 'show_all', new_window_placement: 'in_column' } };
eval(payload.script);
payload.config.behavior.uncontrolled = { value: 42 };
payload.config.high_contrast = true;
payload.config.auto_start = true;
payload.config.glazewm_compat.port = 7890;
applyTrayConfig(payload.config);
let saved = readConfig();
assert.strictEqual(saved.glazewm_compat.port, 7890, 'save uses the pushed port');
assert.strictEqual(saved.behavior.check_for_updates, false, 'tray-pushed update opt-out');
assert.deepStrictEqual(saved.behavior.uncontrolled, { value: 42 });
assert(!('high_contrast' in saved) && !('auto_start' in saved));
assert.deepStrictEqual(Object.keys(saved.hotkeys).sort(), ['disabled', 'scroll_modifier']);
workspaceSplit.value = '1/';
document.getElementById('layout-rows-split').value = '1/';
saved = readConfig();
assert.deepStrictEqual(saved.layout.rows.workspaces[0].split, ['50%', '50%'], 'workspace incomplete split');
assert.deepStrictEqual(saved.layout.rows.split, ['25%', '75%'], 'global incomplete split');
workspaceSplit.value = '';
document.getElementById('layout-rows-split').value = '';
saved = readConfig();
assert.deepStrictEqual(saved.layout.rows.workspaces[0].split, ['50%', '50%'], 'empty workspace edit');
assert.deepStrictEqual(saved.layout.rows.split, ['25%', '75%'], 'empty global edit');
assert.strictEqual(saved.layout.gap, 37);
for (const [section, keys] of Object.entries({layout: ['centering_mode', 'center_columns'],
  appearance: ['active_border'], behavior: ['focus_new_windows', 'focus_follows_mouse', 'keep_awake', 'focus_lock_modifier', 'taskbar_buttons', 'new_window_placement']})) {
  for (const key of keys) assert.strictEqual(saved[section][key], cfg[section][key], section + '.' + key);
}

function input(id, className) {
  const listeners = [];
  const attrs = {};
  return { id, value: '', checked: false, dataset: {}, attrs, customValidity: '', hidden: false, textContent: '',
    classList: { contains(name) { return name === className; } },
    querySelectorAll() { return []; }, querySelector() { return { textContent: '' }; },
    hasAttribute() { return false; }, hasChildNodes() { return true; },
    setAttribute(name, value) { attrs[name] = String(value); },
    getAttribute(name) { return Object.prototype.hasOwnProperty.call(attrs, name) ? attrs[name] : null; },
    setCustomValidity(message) { this.customValidity = message; },
    addEventListener(type, fn) { if (type === 'input') listeners.push(fn); },
    edit(value) { this.value = value; listeners.forEach(fn => fn()); } };
}
const controls = {};
const rows = [];
const tbody = { appendChild(row) { rows.push(row); }, set innerHTML(_) { rows.length = 0; } };
global.document = {
  documentElement: { lang: 'en' },
  getElementById(id) { return id === 'workspace-rows-body' ? tbody : (controls[id] ||= input(id)); },
  querySelectorAll(selector) {
    if (selector === '#workspace-rows-body tr') return rows;
    if (selector === 'input[type="text"], input[type="number"]') {
      return [this.getElementById('layout-rows-split'), this.getElementById('behavior-drag_modifier'), this.getElementById('layout-gap')];
    }
    return [];
  },
  createElement() {
    const ws = input('', 'ws-row-workspaces'), split = input('', 'ws-row-split');
    return { set innerHTML(markup) {
      ws.value = markup.match(/class="ws-row-workspaces" value="([^"]*)"/)[1];
      split.value = markup.match(/class="ws-row-split" value="([^"]*)"/)[1];
    }, querySelector(selector) { return selector === '.ws-row-split' ? split : ws; },
    querySelectorAll() { return [ws, split]; } };
  }
};
global.autoSave = () => {};
global.escAttr = s => s || '';
global.wrapAllInputs = global.addPresetRow = global.refreshDefaultWidthPresetOptions = () => {};
global.loadHotkeysSorted = global.renderFailedHotkeys = global.addRuleRow = global.updateScrollLabels = () => {};
global.refreshCommandLabels = global.refreshDuplicateWarnings = () => {};
global.deleteIcon = '';
eval(section('var localeStrings =', 'function languageOptionsMarkup('));
localeStrings = payload.english;
eval(section('function refreshLocale(', '/* ── Navigation'));
eval(section('var lastValidDragModifier', 'function readScrollModifier()'));
eval(section('function init(cfg)', '/* ── Delete icon'));
eval(section('/* Debounced: text and number inputs */', '/* Troubleshooting */'));
const reloaded = JSON.parse(JSON.stringify(payload.config));
reloaded.layout.gap = 91;
reloaded.behavior.check_for_updates = true;
reloaded.layout.rows.split = ['30%', '70%'];
reloaded.layout.rows.workspaces = [{workspaces: [2], split: ['40%', '60%']}];
global.autoSave = () => { throw Error('reload push must not save'); };
applyReloadConfig(reloaded);
applyReloadConfig(reloaded);
let refreshed = readConfig();
assert.strictEqual(document.getElementById('layout-gap').value, 91);
assert.strictEqual(refreshed.layout.gap, 91);
assert.strictEqual(refreshed.behavior.check_for_updates, true);
assert.deepStrictEqual(refreshed.layout.rows.split, ['30%', '70%']);
assert.strictEqual(rows.length, 1);
assert.deepStrictEqual(refreshed.layout.rows.workspaces[0].split, ['40%', '60%']);
const originalTimeout = global.setTimeout, originalClearTimeout = global.clearTimeout;
const timers = new Map(); let nextTimer = 0;
global.setTimeout = (callback, delay) => { const id = ++nextTimer; timers.set(id, {callback, delay}); return id; };
global.clearTimeout = id => timers.delete(id);
function tick(delay) {
  const pending = Array.from(timers.entries()).filter(([,timer]) => timer.delay === delay);
  for (const [id, timer] of pending) { timers.delete(id); timer.callback(); }
}
const sent = [];
window.ipc = {postMessage(message) { sent.push(JSON.parse(message)); }};
eval(section('/* ── Auto-save', '/* Immediate: toggles'));
const saveNow = () => { autoSave(0); tick(0); };
const reply = success => window.lwmSaveResult(sent.filter(m => m.action === 'save').at(-1).id, success);
function resetSplits(loaded, workspaceLoaded = loaded) {
  const config = JSON.parse(JSON.stringify(payload.config));
  config.layout.rows.split = loaded;
  config.layout.rows.workspaces = [{workspaces: [1], split: workspaceLoaded}];
  init(config);
  return [document.getElementById('layout-rows-split'), rows[0].querySelector('.ws-row-split')];
}
for (const success of [true, false]) {
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
  const first = sent.at(-1), count = sent.length;
  if (success) { g.edit('1/'); w.edit('1/'); }
  saveNow();
  assert.equal(sent.length, count, 'only one save may be in flight');
  window.lwmSaveResult(first.id, success);
  const second = sent.at(-1);
  assert.equal(second.action, 'save'); assert.notEqual(second.id, first.id);
  assert.deepStrictEqual(second.config.layout.rows.split, success ? ['25%', '75%'] : ['30%', '70%']);
  assert.deepStrictEqual(second.config.layout.rows.workspaces[0].split, success ? ['20%', '80%'] : ['40%', '60%']);
  window.lwmSaveResult(first.id, true);
  saveNow(); assert.strictEqual(sent.at(-1).id, second.id, 'stale reply must not release current save');
  window.lwmSaveResult(second.id, true);
  reply(true);
}
for (const full of [true, false]) {
  for (const success of [true, false]) {
    const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
    g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
    const first = sent.at(-1), beforePush = sent.length;
    const changed = JSON.parse(JSON.stringify(payload.config));
    changed.layout.rows.split = ['10%', '90%'];
    changed.layout.rows.workspaces = [{workspaces: [1], split: ['15%', '85%']}];
    if (full) applyReloadConfig(changed); else applyTrayConfig(changed);
    assert.strictEqual(sent.length, beforePush, 'push must not autosave');
    const currentWorkspace = rows[0].querySelector('.ws-row-split');
    if (full || success) { g.edit('1/'); currentWorkspace.edit('1/'); }
    saveNow();
    assert.strictEqual(sent.length, beforePush);
    window.lwmSaveResult(first.id, success);
    const queued = sent.at(-1);
    assert.deepStrictEqual(queued.config.layout.rows.split, full ? ['10%', '90%'] : success ? ['25%', '75%'] : ['30%', '70%']);
    assert.deepStrictEqual(queued.config.layout.rows.workspaces[0].split, full ? ['15%', '85%'] : success ? ['20%', '80%'] : ['40%', '60%']);
    window.lwmSaveResult(queued.id, true);
  }
}
{
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
  const first = sent.at(-1);
  const changed = JSON.parse(JSON.stringify(payload.config));
  changed.layout.rows.split = ['25%', '75%'];
  changed.layout.rows.workspaces = [{workspaces:[1], split:['20%', '80%']}];
  applyReloadConfig(changed);
  window.lwmSaveResult(first.id, false);
  assert.strictEqual(g._rejectedSplitText, undefined, 'pre-refresh failure cannot reject refreshed text');
  const newWorkspace = rows[0].querySelector('.ws-row-split');
  g.edit('1/'); newWorkspace.edit('1/'); saveNow();
  assert.deepStrictEqual(sent.at(-1).config.layout.rows.split, ['25%', '75%']);
  assert.deepStrictEqual(sent.at(-1).config.layout.rows.workspaces[0].split, ['20%', '80%']);
  reply(true);
}
{
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
  const first = sent.at(-1); g.edit('1/'); w.edit('1/'); saveNow();
  const count = sent.length; tick(2000);
  assert.equal(sent.length, count + 1);
  assert.deepStrictEqual(sent.at(-1), {action:'save_result', id:first.id});
  tick(2000); assert.deepStrictEqual(sent.at(-1), {action:'save_result', id:first.id});
  window.lwmSaveResult(first.id, true);
  const second = sent.at(-1);
  assert.deepStrictEqual(second.config.layout.rows.split, ['25%', '75%']);
  assert.deepStrictEqual(second.config.layout.rows.workspaces[0].split, ['20%', '80%']);
  window.lwmSaveResult(first.id, false);
  assert.strictEqual(_pendingSave.id, second.id);
  window.lwmSaveResult(second.id, true);
  assert.equal(timers.size, 0);
}
{
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
  const first = sent.at(-1);
  g.edit('35%, 65%'); w.edit('45%, 55%'); tick(500);
  g.edit('10%, 90%'); w.edit('15%, 85%');
  const count = sent.length;
  window.lwmSaveResult(first.id, true);
  assert.equal(sent.length, count, 'new edit still observes its debounce');
  tick(500);
  assert.deepStrictEqual(sent.at(-1).config.layout.rows.split, ['10%', '90%']);
  assert.deepStrictEqual(sent.at(-1).config.layout.rows.workspaces[0].split, ['15%', '85%']);
  reply(true);
}
for (const success of [true, false]) {
  eval(section('/* ── Auto-save', '/* Immediate: toggles'));
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
  const first = sent.at(-1);
  if (success) { g.edit('1/'); w.edit('1/'); }
  saveNow();
  const count = sent.length;
  window.lwmRequestClose();
  assert.equal(sent.length, count, 'close waits for the pending result');
  tick(2000);
  assert.deepStrictEqual(sent.at(-1), {action:'save_result', id:first.id});
  window.lwmSaveResult(first.id, success);
  const second = sent.at(-1);
  assert.equal(second.action, 'save'); assert.notEqual(second.id, first.id);
  assert.deepStrictEqual(second.config.layout.rows.split, success ? ['25%', '75%'] : ['30%', '70%']);
  assert.deepStrictEqual(second.config.layout.rows.workspaces[0].split, success ? ['20%', '80%'] : ['40%', '60%']);
  window.lwmSaveResult(first.id, true);
  assert.strictEqual(sent.at(-1), second);
  window.lwmSaveResult(second.id, true);
  assert.deepStrictEqual(sent.at(-1), {action:'finish_close'});
  const afterClose = sent.length;
  window.lwmSaveResult(second.id, true); window.lwmRequestClose();
  assert.equal(sent.length, afterClose, 'duplicate close or result does not save again');
}
{
  eval(section('/* ── Auto-save', '/* Immediate: toggles'));
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); saveNow();
  const first = sent.at(-1);
  g.edit('35%, 65%'); w.edit('45%, 55%');
  window.lwmRequestClose();
  g.edit('10%, 90%'); w.edit('15%, 85%');
  window.lwmSaveResult(first.id, true);
  const second = sent.at(-1);
  assert.deepStrictEqual(second.config.layout.rows.split, ['10%', '90%']);
  assert.deepStrictEqual(second.config.layout.rows.workspaces[0].split, ['15%', '85%']);
  window.lwmSaveResult(second.id, true);
  assert.deepStrictEqual(sent.at(-1), {action:'finish_close'});
  assert.equal(timers.size, 0);
}
for (const withPending of [false, true]) {
  eval(section('/* ── Auto-save', '/* Immediate: toggles'));
  resetSplits(['30%', '70%']);
  if (withPending) saveNow();
  const before = sent.length;
  window.lwmRequestClose();
  assert.equal(sent.length, before + 1);
  assert.deepStrictEqual(sent.at(-1), {action:'finish_close'});
  timers.clear();
}
eval(section('/* ── Auto-save', '/* Immediate: toggles'));
const savedAutoSave = autoSave;
global.autoSave = () => {};
const splitShapes = [
  { name:'literal comma', loaded:['25%, 75%'], afterCandidate:['25%', '75%'] },
  { name:'raw spaces', loaded:[' 25% ', '75%'], afterCandidate:['25%', '75%'] },
  { name:'plain entries', loaded:['25%', '75%'], afterCandidate:['25%', '75%'] },
  { name:'invalid segment', loaded:['25%', 'oops'], afterCandidate:['60%', '40%'] }
];
const splitSequences = [
  { name:'untouched save', edit:null, success:true },
  { name:'fallback success then undo', edit:'1/', success:true },
  { name:'fallback failure then undo', edit:'1/', success:false },
  { name:'candidate success then undo', edit:'60%, 40%', success:true, candidate:true },
  { name:'candidate failure then undo', edit:'60%, 40%', success:false, candidate:true },
  { name:'fallback success then paste original', edit:'1/', success:true, paste:true }
];
const splitFailures = [];
function checkSplitPayload(expected, label) {
  const actual = sent.at(-1);
  for (const [location, split] of [['global', actual.config.layout.rows.split],
    ['workspace', actual.config.layout.rows.workspaces[0].split]]) {
    try { assert.deepStrictEqual(split, expected); }
    catch (error) { splitFailures.push(label + ' ' + location + ': ' + error.message); }
  }
}
for (const shape of splitShapes) {
  for (const sequence of splitSequences) {
    const [g, w] = resetSplits(shape.loaded);
    const original = g.value;
    if (sequence.edit !== null) { g.edit(sequence.edit); w.edit(sequence.edit); }
    savedAutoSave(0); tick(0);
    checkSplitPayload(sequence.candidate ? ['60%', '40%'] : shape.loaded, shape.name + ' / ' + sequence.name + ' first save');
    reply(sequence.success);
    if (sequence.paste) { g.edit('1/0'); w.edit('1/0'); }
    if (sequence.edit !== null) { g.edit(original); w.edit(original); }
    savedAutoSave(0); tick(0);
    checkSplitPayload(sequence.candidate && sequence.success ? shape.afterCandidate : shape.loaded,
      shape.name + ' / ' + sequence.name + ' next save');
    reply(true);
  }
}
assert.deepStrictEqual(splitFailures, []);
{
  const [g, w] = resetSplits(['30%', '70%'], ['40%', '60%']);
  g.edit('25%, 75%'); w.edit('20%, 80%'); savedAutoSave(0); tick(0); reply(false);
  savedAutoSave(0); tick(0);
  g.edit('25%, 75%'); w.edit('20%, 80%'); reply(false);
  assert.deepStrictEqual(readConfig().layout.rows.split, ['25%', '75%']);
  assert.deepStrictEqual(readConfig().layout.rows.workspaces[0].split, ['20%', '80%']);
  savedAutoSave(0); tick(0); g.edit('25%, 75%'); w.edit('20%, 80%'); reply(false);
  assert.deepStrictEqual(readConfig().layout.rows.split, ['25%', '75%']);
  assert.deepStrictEqual(readConfig().layout.rows.workspaces[0].split, ['20%', '80%']);
}
global.autoSave = () => {};
const cases = [
  { name: 'intermediate keystroke', loaded: ['50%', '50%'], edits: ['1', '1/'], expected: ['50%', '50%'] },
  { name: 'fully invalid loaded split', loaded: ['1/'], edits: [], expected: ['1/'] },
  { name: 'partly valid fraction', loaded: ['60%', '40%', '1/'], edits: [], expected: ['60%', '40%', '1/'] },
  { name: 'partly valid text', loaded: ['50%', '50%', 'oops'], edits: [], expected: ['50%', '50%', 'oops'] },
  { name: 'raw loaded text', loaded: [' 50% ', '50%'], edits: [], expected: [' 50% ', '50%'] },
  { name: 'tray push during incomplete edit', loaded: ['50%', '50%'], edits: ['1/'], push: ['60%', '40%'], expected: ['50%', '50%'] },
  { name: 'retype displayed split after tray push', loaded: ['50%', '50%'], edits: [], push: ['60%', '40%'], afterPush: ['1', '50%, 50%'], expected: ['50%', '50%'] },
  { name: 'retargeted workspace after tray push', loaded: ['50%', '50%'], edits: [], push: ['60%', '40%'], retarget: true, expected: ['50%', '50%'] },
  { name: 'empty edit', loaded: ['50%', '50%'], edits: [''], expected: ['50%', '50%'] },
  { name: 'valid edit', loaded: ['50%', '50%'], edits: ['1/3, 2/3'], expected: ['1/3', '2/3'], then: '1/' },
  { name: 'new empty workspace row', loaded: ['100%'], edits: [], expected: ['100%'], newRow: true }
];
const failures = [];
for (const test of cases) {
  const config = JSON.parse(JSON.stringify(payload.config));
  config.high_contrast = false;
  config.layout.rows.split = test.loaded;
  config.layout.rows.workspaces = test.newRow ? [] : [{workspaces: [1], split: test.loaded}];
  delete document.getElementById('layout-rows-split')._lastValidSplit;
  init(config);
  if (test.newRow) { addWorkspaceRow(); rows[0].querySelector('.ws-row-workspaces').value = '1'; }
  const globalSplit = document.getElementById('layout-rows-split');
  const rowSplit = rows[0].querySelector('.ws-row-split');
  for (const edit of test.edits) { globalSplit.edit(edit); rowSplit.edit(edit); }
  if (test.retarget) {
    rows[0].querySelector('.ws-row-workspaces').edit('2');
    const retargeted = readConfig();
    assert.deepStrictEqual(retargeted.layout.rows.workspaces[0], { workspaces: [2], split: test.loaded });
    config.layout.rows.workspaces = [retargeted.layout.rows.workspaces[0], { workspaces: [1], split: test.push }];
  }
  if (test.push) {
    if (!test.retarget) {
      config.layout.rows.split = test.push;
      config.layout.rows.workspaces[0].split = test.push;
    }
    applyTrayConfig(config);
  }
  for (const edit of test.afterPush || []) { globalSplit.edit(edit); rowSplit.edit(edit); }
  let result = readConfig();
  try { assert.deepStrictEqual(result.layout.rows.split, test.expected); }
  catch (error) { failures.push(test.name + ' global: ' + error.message); }
  try { assert.deepStrictEqual(result.layout.rows.workspaces[0].split, test.newRow ? ['50%', '50%'] : test.expected); }
  catch (error) { failures.push(test.name + ' workspace: ' + error.message); }
  if (test.then) {
    savedAutoSave(0); tick(0); reply(true);
    globalSplit.edit(test.then); rowSplit.edit(test.then);
    result = readConfig();
    try { assert.deepStrictEqual(result.layout.rows.split, test.expected); }
    catch (error) { failures.push(test.name + ' global fallback: ' + error.message); }
    try { assert.deepStrictEqual(result.layout.rows.workspaces[0].split, test.expected); }
    catch (error) { failures.push(test.name + ' workspace fallback: ' + error.message); }
  }
}
assert.deepStrictEqual(failures, []);
{
  const makeOpt = (value, textContent) => {
    const classes = new Set(), attrs = {};
    return { dataset: { value }, textContent, attrs,
      classList: { add: c => classes.add(c), remove: c => classes.delete(c), contains: c => classes.has(c) },
      setAttribute: (k, v) => { attrs[k] = v; } };
  };
  const label = { textContent: '' };
  const opts = [makeOpt('grid', 'Grid'), makeOpt('strip', 'Strip')];
  const comboEl = { dataset: {},
    querySelectorAll: s => s === '.combobox-option' ? opts : [],
    querySelector: s => s === '.combobox-text' ? label : { textContent: '' } };
  controls['cb-overview-layout'] = comboEl;
  const assertSelected = expected => {
    assert.strictEqual(comboEl.dataset.value, expected);
    assert.strictEqual(label.textContent, expected === 'strip' ? 'Strip' : 'Grid');
    for (const opt of opts) {
      const selected = opt.dataset.value === expected;
      assert.strictEqual(opt.classList.contains('selected'), selected);
      assert.strictEqual(opt.attrs['aria-selected'], String(selected));
    }
  };
  const hidden = { zoom: 0.35, backdrop_color: '112233', all_monitors: true, background_opacity: 120 };
  const assertHidden = actual => {
    for (const [key, value] of Object.entries(hidden)) {
      assert.strictEqual(actual[key], value, 'hidden overview.' + key);
    }
  };
  const withStrip = JSON.parse(JSON.stringify(payload.config));
  withStrip.overview = { layout: 'strip', render: 'live', ...hidden };
  init(withStrip);
  assertSelected('strip');
  let savedOverview = readConfig().overview;
  assert.strictEqual(savedOverview.layout, 'strip');
  assertHidden(savedOverview);
  setCb('cb-overview-layout', 'grid');
  assertSelected('grid');
  savedOverview = readConfig().overview;
  assert.strictEqual(savedOverview.layout, 'grid');
  assertHidden(savedOverview);
  const missingLayout = JSON.parse(JSON.stringify(payload.config));
  missingLayout.overview = { render: 'live', ...hidden };
  init(missingLayout);
  assertSelected('grid');
  savedOverview = readConfig().overview;
  assert.strictEqual(savedOverview.layout, 'grid');
  assertHidden(savedOverview);
  const missingOverview = JSON.parse(JSON.stringify(payload.config));
  delete missingOverview.overview;
  init(missingOverview);
  assertSelected('grid');
  assert.strictEqual(readConfig().overview.layout, 'grid');
  setCb('cb-overview-layout', 'strip');
  assertSelected('strip');
  assert.strictEqual(readConfig().overview.layout, 'strip');
}
{
  eval(section('/* ── Auto-save', '/* Immediate: toggles'));
  timers.clear();
  const dragEl = document.getElementById('behavior-drag_modifier');
  const dragErr = document.getElementById('behavior-drag_modifier-error');
  const gapEl = document.getElementById('layout-gap');
  const loadDrag = value => {
    const cfg = JSON.parse(JSON.stringify(payload.config));
    cfg.behavior.drag_modifier = value;
    init(cfg);
  };
  const assertDragValid = () => {
    assert.strictEqual(dragEl.attrs['aria-invalid'], 'false');
    assert.strictEqual(dragEl.customValidity, '');
    assert.strictEqual(dragErr.hidden, true);
    assert.strictEqual(dragErr.textContent, '');
  };
  const assertDragInvalid = expectedMessage => {
    assert.strictEqual(dragEl.attrs['aria-invalid'], 'true');
    assert.ok(dragEl.customValidity.length > 0);
    assert.strictEqual(dragErr.hidden, false);
    assert.strictEqual(dragErr.textContent, expectedMessage);
  };

  loadDrag('Win');
  assert.strictEqual(dragEl.value, 'Win');
  assertDragValid();
  autoSave(0); tick(0);
  assert.strictEqual(sent.at(-1).config.behavior.drag_modifier, 'Win');
  reply(true);

  for (const invalidValue of ['Windows', 'Win Shift', 'Win+']) {
    const before = sent.length;
    timers.clear();
    dragEl.edit(invalidValue);
    assertDragInvalid(payload.english['settings.behavior.drag_modifier.invalid']);
    assert.strictEqual(timers.size, 0, 'invalid drag modifier must not schedule autosave');
    assert.strictEqual(sent.length, before);
  }
  gapEl.edit('42');
  assert.ok(timers.size > 0, 'editing another field while drag modifier is invalid still saves');
  tick(500);
  assert.strictEqual(sent.at(-1).config.layout.gap, 42);
  assert.strictEqual(sent.at(-1).config.behavior.drag_modifier, 'Win');
  reply(true);

  // Valid edit promotes only after matching-generation save success.
  dragEl.edit('Ctrl+Alt');
  assertDragValid();
  tick(500);
  const failedSave = sent.at(-1);
  assert.strictEqual(failedSave.config.behavior.drag_modifier, 'Ctrl+Alt');
  dragEl.edit('Windows');
  assertDragInvalid(payload.english['settings.behavior.drag_modifier.invalid']);
  window.lwmSaveResult(failedSave.id, false);
  gapEl.edit('43'); tick(500);
  assert.strictEqual(sent.at(-1).config.behavior.drag_modifier, 'Win', 'failed save must not promote drag modifier');
  reply(true);

  dragEl.edit('shift + alt');
  assertDragValid();
  tick(500);
  const okSave = sent.at(-1);
  assert.strictEqual(okSave.config.behavior.drag_modifier, 'shift + alt');
  dragEl.edit('Windows');
  assertDragInvalid(payload.english['settings.behavior.drag_modifier.invalid']);
  window.lwmSaveResult(okSave.id, true);
  gapEl.edit('44'); tick(500);
  assert.strictEqual(sent.at(-1).config.behavior.drag_modifier, 'shift + alt', 'accepted save must promote drag modifier');
  reply(true);

  // Locale refresh updates an active invalid message.
  refreshLocale(payload.chinese, 'zh-CN');
  assertDragInvalid(payload.chinese['settings.behavior.drag_modifier.invalid']);
  refreshLocale(payload.english, 'en');
  assertDragInvalid(payload.english['settings.behavior.drag_modifier.invalid']);

  // Reload resets the field and clears invalid state.
  const reloadedDrag = JSON.parse(JSON.stringify(payload.config));
  reloadedDrag.behavior.drag_modifier = 'RWin';
  applyReloadConfig(reloadedDrag);
  assert.strictEqual(dragEl.value, 'RWin');
  assertDragValid();

  // Clearing to empty string or 'none' clears invalid state and saves 'none'.
  dragEl.edit('Windows');
  assertDragInvalid(payload.english['settings.behavior.drag_modifier.invalid']);
  dragEl.edit('');
  assertDragValid();
  tick(500);
  assert.strictEqual(sent.at(-1).config.behavior.drag_modifier, 'none');
  reply(true);

  dragEl.edit('Windows');
  assertDragInvalid(payload.english['settings.behavior.drag_modifier.invalid']);
  dragEl.edit('none');
  assertDragValid();
  tick(500);
  assert.strictEqual(sent.at(-1).config.behavior.drag_modifier, 'none');
  reply(true);
}
global.setTimeout = originalTimeout; global.clearTimeout = originalClearTimeout;
"#;
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required for the Settings JavaScript test");
        let mut config = crate::config::Config::default();
        config.layout.centering_mode = crate::config::CenteringModeConfig::OnOverflow;
        config.layout.center_columns.center_columns = crate::config::CenterColumnsConfig::Fit;
        config.appearance.active_border = true;
        config.behavior.focus_new_windows = false;
        config.behavior.check_for_updates = false;
        config.behavior.focus_follows_mouse = true;
        config.behavior.keep_awake = true;
        config.behavior.focus_lock_modifier = "F13".to_string();
        config.behavior.taskbar_buttons = crate::config::TaskbarButtons::ShowAll;
        config.behavior.new_window_placement = crate::config::NewWindowPlacement::InColumn;
        let payload = serde_json::json!({
            "html": SETTINGS_HTML,
            "script": super::tray_config_script(&config).unwrap(),
            "config": config,
            "english": serde_json::from_str::<serde_json::Value>(&crate::locale::page_json("en")).unwrap(),
            "chinese": serde_json::from_str::<serde_json::Value>(&crate::locale::page_json("zh-CN")).unwrap(),
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn filtered_width_presets_preserve_selected_fractions_on_save_and_reload() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let configs: Vec<_> = ["", "secondary_default_width_preset = 3", "secondary_default_width_preset = 4"]
            .iter()
            .map(|secondary| {
                let source = format!(
                    "[layout]\nwidth_presets = [nan, 1.5, 0.25, 0.75]\ndefault_width_preset = 3\n{secondary}\n"
                );
                let mut config: crate::config::Config = toml::from_str(&source).unwrap();
                config.validate();
                assert_eq!(config.layout.width_presets, [1.5, 0.25, 0.75]);
                assert_eq!(config.layout.default_width_preset, 2);
                config
            })
            .collect();
        let script = r#"
const assert = require('assert');
const payload = JSON.parse(require('fs').readFileSync(0, 'utf8'));
function section(start, end) {
  const a = payload.html.indexOf(start), b = payload.html.indexOf(end, a);
  assert(a >= 0 && b > a, 'missing Settings function: ' + start);
  return payload.html.slice(a, b);
}
function element() {
  return { value: '', checked: false, dataset: {}, hidden: true,
    classList: { add() {}, remove() {} },
    querySelectorAll() { return []; }, querySelector() { return element(); },
    hasChildNodes() { return true; }, addEventListener() {},
    setCustomValidity() {}, setAttribute() {} };
}
const controls = {}, rows = {width: [], height: []};
const bodies = Object.fromEntries(Object.keys(rows).map(kind => [kind, {
  appendChild(row) { rows[kind].push(row); row.isConnected = true; row.kind = kind; },
  set innerHTML(_) { rows[kind].forEach(row => { row.isConnected = false; }); rows[kind].length = 0; }
}]));
global.document = {
  getElementById(id) {
    if (id === 'width-presets-body') return bodies.width;
    if (id === 'height-presets-body') return bodies.height;
    return controls[id] ||= element();
  },
  querySelectorAll(selector) {
    if (selector === '#width-presets-body tr') return rows.width;
    if (selector === '#height-presets-body tr') return rows.height;
    return [];
  },
  createElement() {
    const input = element(), button = element();
    const row = { isConnected: false,
      set innerHTML(markup) { input.value = markup.match(/class="preset-val" value="([^"]*)"/)[1]; },
      querySelector(selector) { return selector === '.row-delete' ? button : input; },
      remove() { rows[this.kind].splice(rows[this.kind].indexOf(this), 1); this.isConnected = false; } };
    button.closest = () => row;
    return row;
  }
};
global.window = { _initConfig: {} };
global.wrapAllInputs = global.initCombobox = global.autoSave = () => {};
global.t = (key, args) => args ? String(args.percent) : key;
global.escHtml = value => String(value);
global.deleteIcon = '';
global.loadHotkeysSorted = global.renderFailedHotkeys = global.addRuleRow = global.updateScrollLabels = () => {};
global.readRules = global.readWorkspaceNames = global.readDisabledHotkeys = global.readWorkspaceRows = () => [];
global.readHotkeys = () => ({});
global.readScrollModifier = () => 'none';
global.readRowSplit = (_, fallback) => fallback;
eval(section('var lastValidDragModifier', 'function readScrollModifier()'));
eval(section('function val(id)', 'function applyTrayConfig('));
eval(section('function init(cfg)', '/* ── Delete icon'));
eval(section('function readConfig(', 'function readWorkspaceNames()'));
const failures = [];
function check(name, fn) { try { fn(); } catch (error) { failures.push(name + ': ' + error.message); } }
for (const [index, config] of payload.configs.entries()) {
  const original = JSON.parse(JSON.stringify(config));
  init(config);
  document.getElementById('layout-gap').value = '37';
  const saved = readConfig();
  const secondary = [null, 1, 2][index];
  check(index + ' unrelated edit', () => assert.strictEqual(saved.layout.gap, 37));
  check(index + ' filtered presets', () => assert.deepStrictEqual(saved.layout.width_presets, [0.25, 0.75]));
  check(index + ' primary index', () => assert.strictEqual(saved.layout.default_width_preset, 1));
  check(index + ' secondary index or absence', () => assert.strictEqual(saved.layout.secondary_default_width_preset, secondary));
  check(index + ' repeated save', () => assert.deepStrictEqual(readConfig().layout, saved.layout));
  check(index + ' input unchanged', () => assert.deepStrictEqual(config, original));
  applyReloadConfig(saved);
  const reloaded = readConfig();
  check(index + ' reloaded presets', () => assert.deepStrictEqual(reloaded.layout.width_presets, [0.25, 0.75]));
  check(index + ' reloaded primary fraction', () => assert.strictEqual(reloaded.layout.width_presets[reloaded.layout.default_width_preset - 1], 0.25));
  check(index + ' reloaded secondary index or absence', () => assert.strictEqual(reloaded.layout.secondary_default_width_preset, secondary));
  if (secondary !== null) {
    check(index + ' reloaded secondary fraction', () => assert.strictEqual(
      reloaded.layout.width_presets[reloaded.layout.secondary_default_width_preset - 1], [null, 0.25, 0.75][index]));
  }
}
const edited = JSON.parse(JSON.stringify(payload.configs[2]));
edited.layout.width_presets = [0.25, 0.5, 0.75];
edited.layout.default_width_preset = 2;
edited.layout.secondary_default_width_preset = 3;
init(edited);
function editRow(index, value) {
  rows.width[index].querySelector('input').value = value;
  refreshDefaultWidthPresetOptions();
}
editRow(0, '');
let current = readConfig().layout;
check('edit before selections', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.5, 0.75], 1, 2]));
editRow(1, '');
editRow(2, '');
current = readConfig().layout;
check('all-invalid fallback', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.75], 1, 1]));
editRow(1, '0.5');
editRow(2, '0.75');
current = readConfig().layout;
check('restore edited selections', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.5, 0.75], 1, 2]));
removePresetRow(rows.width[1].querySelector('.row-delete'), 'width');
current = readConfig().layout;
check('delete selected primary', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.75], 1, 1]));

init(edited);
editRow(2, '');
current = readConfig().layout;
check('invalid secondary inherits primary', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.25, 0.5], 2, null]));
editRow(2, '0.75');
current = readConfig().layout;
check('restore invalid secondary', () => assert.strictEqual(current.secondary_default_width_preset, 3));
removePresetRow(rows.width[2].querySelector('.row-delete'), 'width');
current = readConfig().layout;
check('deleted secondary inherits primary', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.25, 0.5], 2, null]));
check('deleted secondary stays cleared on repeated save', () => assert.strictEqual(readConfig().layout.secondary_default_width_preset, null));

const filtered = JSON.parse(JSON.stringify(edited));
filtered.layout.width_presets = [1.5, 0.5, 0.75];
filtered.layout.secondary_default_width_preset = 1;
init(filtered);
current = readConfig().layout;
check('initially filtered secondary inherits primary', () => assert.deepStrictEqual(
  [current.width_presets, current.default_width_preset, current.secondary_default_width_preset], [[0.5, 0.75], 1, null]));
editRow(0, '0.25');
check('restore initially filtered secondary', () => assert.strictEqual(readConfig().layout.secondary_default_width_preset, 1));

const absent = JSON.parse(JSON.stringify(edited));
delete absent.layout.secondary_default_width_preset;
applyReloadConfig(absent);
current = readConfig().layout;
check('reload clears configured secondary', () => assert(!('secondary_default_width_preset' in current)));
assert.deepStrictEqual(failures, []);
"#;
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required for the Settings JavaScript test");
        let payload = serde_json::json!({ "html": SETTINGS_HTML, "configs": configs });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn non_config_inputs_stay_out_of_config_autosave() {
        for (element, id) in [
            ("input", "nav-search"),
            ("input", "report-title"),
            ("input", "report-affected_apps"),
            ("textarea", "report-actual"),
            ("textarea", "report-expected"),
            ("textarea", "report-repro"),
            ("div", "report-category"),
            ("div", "report-regression"),
        ] {
            let input = SETTINGS_HTML
                .split(&format!("<{element}"))
                .find(|tag| tag.contains(&format!("id=\"{id}\"")))
                .unwrap_or_else(|| panic!("{id} control missing"));
            let tag = &input[..input.find('>').unwrap()];
            assert!(tag.contains("data-no-config"), "{id}: {tag}");
            if element != "div" {
                assert!(tag.contains("autocomplete=\"off\""), "{id}: {tag}");
            }
        }
    }

    #[test]
    fn mouse_resize_is_wired_into_settings_config() {
        assert!(SETTINGS_HTML.contains("id=\"cb-layout-mouse_resize\""));
        assert!(SETTINGS_HTML
            .contains("setCb('cb-layout-mouse_resize', cfg.layout.mouse_resize || 'presets');"));
        assert!(SETTINGS_HTML.contains("mouse_resize: cbVal('cb-layout-mouse_resize')"));
    }

    #[test]
    fn offscreen_mode_is_wired_into_settings_config() {
        assert!(SETTINGS_HTML.contains("id=\"cb-layout-offscreen_mode\""));
        assert!(SETTINGS_HTML
            .contains("setCb('cb-layout-offscreen_mode', cfg.layout.offscreen_mode || 'bleed');"));
        assert!(SETTINGS_HTML.contains("offscreen_mode: cbVal('cb-layout-offscreen_mode')"));
    }

    #[test]
    fn center_columns_is_wired_into_settings_config() {
        assert!(SETTINGS_HTML.contains("id=\"cb-layout-center_columns\""));
        assert!(SETTINGS_HTML
            .contains("setCb('cb-layout-center_columns', cfg.layout.center_columns || 'off');"));
        assert!(SETTINGS_HTML.contains("center_columns: cbVal('cb-layout-center_columns')"));
    }

    #[test]
    fn reduce_motion_on_battery_is_wired_into_settings_config() {
        assert!(SETTINGS_HTML.contains("id=\"animation-reduce_motion_on_battery\""));
        assert!(SETTINGS_HTML.contains(
            "setChecked('animation-reduce_motion_on_battery', anim.reduce_motion_on_battery !== false);"
        ));
        assert!(SETTINGS_HTML
            .contains("reduce_motion_on_battery: checked('animation-reduce_motion_on_battery')"));
    }

    #[test]
    fn default_width_preset_uses_custom_combobox() {
        assert!(SETTINGS_HTML.contains("class=\"card\" id=\"default-width-preset-card\""));
        assert!(SETTINGS_HTML.contains(
            "<div class=\"combobox\" id=\"cb-layout-default_width_preset\" aria-label=\"\" data-i18n-aria-label=\"settings.text.default_width_preset_for_new_windows\"></div>"
        ));
        assert!(!SETTINGS_HTML.contains("<select id=\"layout-default_width_preset\""));
        assert!(
            !SETTINGS_HTML.contains("<input type=\"number\" id=\"layout-default_width_preset\"")
        );
        assert!(SETTINGS_HTML
            .contains("refreshDefaultWidthPresetOptions(cfg.layout.default_width_preset || 1);"));
        assert!(SETTINGS_HTML.contains("presetRow = entry.row"));
        assert!(SETTINGS_HTML.contains("t('settings.text.preset_index_percent', {index: index + 1"));
        assert!(SETTINGS_HTML
            .contains("row.querySelector('.row-delete').disabled = row === onlyValidRow;"));
        assert!(SETTINGS_HTML.contains("widthPresets = lastValidWidthPresets.slice();"));
        assert!(SETTINGS_HTML.contains("parseInt(cbVal('cb-layout-default_width_preset'), 10)"));
        assert!(SETTINGS_HTML.contains("default_width_preset: defaultWidthPreset"));
    }

    #[test]
    fn gesture_combos_offer_and_preserve_no_action_and_custom_commands() {
        let no_action = "var options = '<div class=\"combobox-option' + (current === '' ? ' selected' : '') + '\" data-value=\"\" data-i18n=\"settings.text.no_action\">' + escHtml(t('settings.text.no_action')) + '</div>' +";
        let catalog_options = "CMD_ORDER.map(function(cmd) {";
        assert!(
            SETTINGS_HTML.find(no_action).unwrap() < SETTINGS_HTML.find(catalog_options).unwrap()
        );
        assert!(SETTINGS_HTML.contains(
            "var currentLabel = current === '' ? t('settings.text.no_action') : cmdLabel(current);"
        ));
        assert!(SETTINGS_HTML.contains(
            "if (!matched && showUnknown) cb.querySelector('.combobox-text').textContent = value;"
        ));
        assert!(SETTINGS_HTML
            .contains("setCb('cb-gestures-swipe_left', cfg.gestures.swipe_left, true);"));
        assert!(SETTINGS_HTML.contains("return el ? (el.dataset.value || '') : '';"));
        assert!(SETTINGS_HTML.contains("swipe_left: cbVal('cb-gestures-swipe_left')"));
        assert!(SETTINGS_HTML.contains("scroll_down: cbVal('cb-gestures-scroll_down')"));
        assert!(SETTINGS_HTML.contains("var gestureCaptureSecs = 0;"));
        assert!(SETTINGS_HTML.contains(
            "gestureCaptureSecs = (cfg.gestures && cfg.gestures.diagnostic_capture_secs) || 0;"
        ));
        assert!(SETTINGS_HTML.contains("diagnostic_capture_secs: gestureCaptureSecs"));
        assert!(SETTINGS_HTML
            .contains("setChecked('gestures-raw_input', cfg.gestures.raw_input === true)"));
        assert!(SETTINGS_HTML.contains("raw_input: checked('gestures-raw_input')"));
    }

    #[test]
    fn wheel_swipes_settings_control_loads_and_saves() {
        assert!(SETTINGS_HTML.contains("type=\"checkbox\" id=\"gestures-wheel_swipes\""));
        assert!(SETTINGS_HTML
            .contains("setChecked('gestures-wheel_swipes', cfg.gestures.wheel_swipes !== false)"));
        assert!(SETTINGS_HTML.contains("wheel_swipes: checked('gestures-wheel_swipes')"));
    }

    #[test]
    fn window_rule_size_inputs_are_optional_positive_integers() {
        for (field, control, label) in [
            (
                "match_max_width",
                "rule-max-width",
                "settings.text.max_width",
            ),
            (
                "match_max_height",
                "rule-max-height",
                "settings.text.max_height",
            ),
        ] {
            assert!(SETTINGS_HTML.contains(&format!(
                "type=\"number\" min=\"1\" step=\"1\" class=\"{control} opt-num\""
            )));
            assert!(SETTINGS_HTML.contains(&format!("data-i18n=\"{label}\"")));
            assert!(SETTINGS_HTML.contains(&format!("delete r.{field};")));
            assert!(SETTINGS_HTML.contains(&format!("r.{field} =")));
        }
    }

    #[test]
    fn window_rule_column_width_roundtrip_is_validated() {
        assert!(SETTINGS_HTML.contains(
            "class=\"rule-column-width opt-num\" data-i18n-placeholder=\"settings.text.auto\""
        ));
        assert!(SETTINGS_HTML.contains("min=\"0.05\" max=\"1\" step=\"any\""));
        assert!(SETTINGS_HTML
            .contains("var columnWidth = r.column_width != null ? String(r.column_width) : '';"));
        assert!(SETTINGS_HTML.contains("delete r.column_width;"));
        assert!(SETTINGS_HTML.contains("r.column_width = columnWidth;"));
        assert!(SETTINGS_HTML.contains("Number.isFinite(width) && width >= 0.05 && width <= 1.0"));
        assert!(SETTINGS_HTML.contains(
            "t('settings.text.enter_a_finite_fraction_from_0_05_to_1_0_or_leave_this_blank')"
        ));
        assert!(!SETTINGS_HTML.contains("validateRuleColumnWidths"));
        assert!(SETTINGS_HTML.contains("Object.assign({}, tr._rule || {})"));
    }

    #[test]
    fn drag_modifier_tokens_match_config_schema_and_parser() {
        use std::collections::HashSet;

        let start = SETTINGS_HTML
            .find("var DRAG_MODIFIER_TOKENS = Object.create(null);")
            .expect("missing DRAG_MODIFIER_TOKENS declaration");
        let list_start = SETTINGS_HTML[start..]
            .find('[')
            .map(|offset| start + offset + 1)
            .expect("missing DRAG_MODIFIER_TOKENS array start");
        let list_end = SETTINGS_HTML[list_start..]
            .find(']')
            .map(|offset| list_start + offset)
            .expect("missing DRAG_MODIFIER_TOKENS array end");
        let array_body = &SETTINGS_HTML[list_start..list_end];

        let mut js_tokens = Vec::new();
        let mut js_set = HashSet::new();
        for part in array_body.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let token = trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .unwrap_or_else(|| panic!("expected single-quoted token, got {trimmed:?}"));
            assert!(!token.is_empty(), "empty token in DRAG_MODIFIER_TOKENS");
            assert!(
                js_set.insert(token.to_ascii_uppercase()),
                "duplicate token {token:?} in DRAG_MODIFIER_TOKENS"
            );
            js_tokens.push(token);
        }

        let schema_set: HashSet<String> = crate::config::config_schema::DRAG_MODIFIER_NAMES
            .iter()
            .map(|name| name.to_ascii_uppercase())
            .collect();
        assert_eq!(js_set, schema_set);

        for token in js_tokens {
            assert!(
                matches!(
                    leopardwm_platform_win32::parse_drag_modifier_string(token),
                    Some(Some(_))
                ),
                "parse_drag_modifier_string({token:?}) did not return Some(Some(_))"
            );
        }
    }

    #[test]
    #[ignore = "Needs Node.js on PATH for the optional Settings JavaScript check"]
    fn drag_modifier_js_validation_matches_rust_parser() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let mut samples: Vec<String> = [
            "",
            "   ",
            " \u{FEFF} ",
            "none",
            "NONE",
            " None ",
            "Ctrl",
            "Control",
            "LCtrl",
            "RCtrl",
            "Alt",
            "LAlt",
            "RAlt",
            "Menu",
            "LMenu",
            "Shift",
            "LShift",
            "RShift",
            "Win",
            "Super",
            "Meta",
            "LWin",
            "RWin",
            "\u{FEFF}Win",
            "Win\u{FEFF}",
            "Win+\u{FEFF}Shift",
            "\u{0085}Win\u{0085}",
            "Win+\u{0085}Shift",
            "ctrl+alt",
            "ALT + rshift",
            "  shift + menu + rwin  ",
            "Super+Control+LAlt",
            "Windows",
            "Win Shift",
            "Win+",
            "+Win",
            "Win++Shift",
            "Win+ +Shift",
            "Win+none",
            "Win+H",
            "Cmd",
            "Option",
            "Hyper",
            "AltGr",
            "W\u{0131}n",
            "Alt+A",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        for f in 1..=24 {
            samples.push(format!("F{f}"));
            samples.push(format!("Alt+F{f}"));
        }

        let cases: Vec<_> = samples
            .iter()
            .map(|input| {
                serde_json::json!({
                    "input": input,
                    "valid": leopardwm_platform_win32::parse_drag_modifier_string(input).is_some(),
                })
            })
            .collect();
        let rust_names: Vec<String> = crate::config::config_schema::DRAG_MODIFIER_NAMES
            .iter()
            .map(|name| name.to_ascii_uppercase())
            .collect();

        let script = r#"
const assert = require('assert');
const payload = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const html = payload.html;
const a = html.indexOf('var lastValidDragModifier');
const b = html.indexOf('function readScrollModifier()', a);
assert(a >= 0 && b > a, 'missing drag modifier validation functions');
eval(html.slice(a, b));
assert.deepStrictEqual(Object.keys(DRAG_MODIFIER_TOKENS).sort(), payload.rustNames.slice().sort());
const mismatches = [];
for (const c of payload.cases) {
  const actual = isValidDragModifier(c.input);
  if (actual !== c.valid) {
    mismatches.push({ input: c.input, expected: c.valid, actual });
  }
}
assert.deepStrictEqual(mismatches, []);
"#;
        let mut child = Command::new("node")
            .args(["-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Node.js is required for the Settings JavaScript test");
        let payload = serde_json::json!({
            "html": SETTINGS_HTML,
            "rustNames": rust_names,
            "cases": cases,
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn rows_and_move_window_across_rows_and_rule_row_are_wired_into_settings_html() {
        // Layout rows inputs
        assert!(SETTINGS_HTML.contains("id=\"layout-rows-split\""));
        assert!(SETTINGS_HTML.contains("id=\"layout-rows-gap\""));
        assert!(SETTINGS_HTML.contains("setVal('layout-rows-split', rowsSplit);"));
        assert!(SETTINGS_HTML.contains("setVal('layout-rows-gap',"));
        assert!(SETTINGS_HTML.contains("rows: {"));
        assert!(SETTINGS_HTML.contains("gap: num('layout-rows-gap')"));

        assert!(SETTINGS_HTML.contains("id=\"workspace-rows-body\""));
        assert!(SETTINGS_HTML.contains("addWorkspaceRow"));
        assert!(SETTINGS_HTML.contains("removeWorkspaceRow"));
        assert!(SETTINGS_HTML.contains("readWorkspaceRows"));

        for option in [
            "focus_crosses_monitors",
            "focus_wrap",
            "move_crosses_monitors",
        ] {
            assert!(SETTINGS_HTML.contains(&format!("id=\"behavior-{option}\"")));
            assert!(SETTINGS_HTML.contains(&format!(
                "setChecked('behavior-{option}', cfg.behavior.{option} === true);"
            )));
            assert!(SETTINGS_HTML.contains(&format!("{option}: checked('behavior-{option}')")));
        }

        // Behavior move_window_across_rows toggle
        assert!(SETTINGS_HTML.contains("id=\"behavior-move_window_across_rows\""));
        assert!(SETTINGS_HTML.contains(
            "setChecked('behavior-move_window_across_rows', cfg.behavior.move_window_across_rows === true);"
        ));
        assert!(SETTINGS_HTML
            .contains("move_window_across_rows: checked('behavior-move_window_across_rows')"));

        // Window rules row input
        assert!(SETTINGS_HTML.contains("class=\"rule-row opt-num\""));
        assert!(SETTINGS_HTML.contains("min=\"1\" max=\"4\""));
        assert!(SETTINGS_HTML.contains("delete r.row;"));
        assert!(SETTINGS_HTML.contains("if (rowv >= 1 && rowv <= 4) r.row = rowv;"));
        assert!(SETTINGS_HTML
            .contains("parts.push(t('settings.text.row_index', {index:rowEl.value.trim()}));"));
        assert!(
            SETTINGS_HTML.contains("for (var i = Math.max(1, start); i <= Math.min(9, end); i++)")
        );
    }
}
