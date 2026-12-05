//! Hyprland-syntax configuration.
//!
//! Reads `~/.config/ekkisuwm/ekkisuwm.conf` (or `--config PATH`). The grammar is
//! Hyprland's: `section { key = value }`, nested sections, `section:key = v`,
//! `$var = value`, `source = path`, `#` comments, and the keywords `bind`,
//! `bindm`, `bindel`, `exec-once`, `exec`, `bezier`, `animation`,
//! `windowrule`/`windowrulev2` and `env`. Unknown keys are kept and reported
//! once, never fatal: a config written for Hyprland loads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::anim::{Bezier, Spec};

pub const DEFAULT_CONFIG: &str = include_str!("../ekkisuwm.conf");

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub a: u32,
    pub b: u32,
    pub angle: f32,
}

#[derive(Clone, Debug)]
pub struct Bind {
    pub mods: u16,
    pub key: String,
    pub dispatcher: String,
    pub arg: String,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub effect: String,
    pub matchers: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub values: HashMap<String, String>,
    pub binds: Vec<Bind>,
    pub mouse_binds: Vec<Bind>,
    pub exec_once: Vec<String>,
    pub exec: Vec<String>,
    pub beziers: HashMap<String, Bezier>,
    pub animations: HashMap<String, (bool, f32, String, String)>,
    pub rules: Vec<Rule>,
    pub env: Vec<(String, String)>,
    pub unknown: Vec<String>,
    pub errors: Vec<String>,
    pub sources: Vec<PathBuf>,
    /// Every key the window manager has looked up: the keys it understands.
    /// `keyword` uses it to reject typos.
    pub read_keys: std::cell::RefCell<std::collections::HashSet<String>>,
}

pub const MOD_SHIFT: u16 = 1;
pub const MOD_CTRL: u16 = 4;
pub const MOD_ALT: u16 = 8;
pub const MOD_SUPER: u16 = 64;

pub fn parse_mods(text: &str) -> u16 {
    let mut mods = 0;
    for word in text.split([' ', '_', '&', '+']).filter(|w| !w.is_empty()) {
        mods |= match word.to_ascii_uppercase().as_str() {
            "SUPER" | "WIN" | "LOGO" | "MOD4" | "META" => MOD_SUPER,
            "SHIFT" => MOD_SHIFT,
            "CTRL" | "CONTROL" => MOD_CTRL,
            "ALT" | "MOD1" => MOD_ALT,
            _ => 0,
        };
    }
    mods
}

/// `rgba(33ccffee)`, `rgb(33ccff)`, `0xee33ccff`, `#33ccff[ee]` → ARGB.
pub fn parse_color(text: &str) -> Option<u32> {
    let t = text.trim();
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    if let Some(inner) = t.strip_prefix("rgba(").and_then(|s| s.strip_suffix(')')) {
        if inner.contains(',') {
            let p: Vec<f32> = inner.split(',').filter_map(|v| v.trim().parse().ok()).collect();
            if p.len() == 4 {
                let a = if p[3] <= 1.0 { p[3] * 255.0 } else { p[3] };
                return Some(((a as u32) << 24) | ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32);
            }
            return None;
        }
        let v = hex(inner)?;
        return Some((v >> 8) | ((v & 0xff) << 24));
    }
    if let Some(inner) = t.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        if inner.contains(',') {
            let p: Vec<u32> = inner.split(',').filter_map(|v| v.trim().parse().ok()).collect();
            return (p.len() == 3).then(|| 0xff00_0000 | (p[0] << 16) | (p[1] << 8) | p[2]);
        }
        return Some(0xff00_0000 | hex(inner)?);
    }
    if let Some(h) = t.strip_prefix("0x") {
        return hex(h);
    }
    if let Some(h) = t.strip_prefix('#') {
        return match h.len() {
            6 => Some(0xff00_0000 | hex(h)?),
            8 => {
                let v = hex(h)?;
                Some((v >> 8) | ((v & 0xff) << 24))
            }
            _ => None,
        };
    }
    None
}

pub fn parse_gradient(text: &str) -> Option<Gradient> {
    let mut colors = Vec::new();
    let mut angle = 0.0;
    for word in text.split_whitespace() {
        if let Some(deg) = word.strip_suffix("deg") {
            angle = deg.parse().unwrap_or(0.0);
        } else if let Some(c) = parse_color(word) {
            colors.push(c);
        }
    }
    let a = *colors.first()?;
    let b = *colors.last()?;
    Some(Gradient { a, b, angle })
}

/// The parent of each animation leaf, as in Hyprland's animation tree.
fn anim_parent(name: &str) -> Option<&'static str> {
    Some(match name {
        "windowsIn" | "windowsOut" | "windowsMove" => "windows",
        "fadeIn" | "fadeOut" | "fadeSwitch" | "fadeShadow" | "fadeDim" | "fadeLayers" => "fade",
        "workspacesIn" | "workspacesOut" | "specialWorkspace" => "workspaces",
        "specialWorkspaceIn" | "specialWorkspaceOut" => "specialWorkspace",
        "windows" | "fade" | "border" | "borderangle" | "workspaces" | "layers" => "global",
        _ => return None,
    })
}

impl Config {
    fn empty() -> Config {
        let mut beziers = HashMap::new();
        // Hyprland's built-in "default" curve.
        beziers.insert("default".into(), Bezier { x1: 0.0, y1: 0.75, x2: 0.15, y2: 1.0 });
        beziers.insert("linear".into(), Bezier::LINEAR);
        Config {
            values: HashMap::new(),
            binds: Vec::new(),
            mouse_binds: Vec::new(),
            exec_once: Vec::new(),
            exec: Vec::new(),
            beziers,
            animations: HashMap::new(),
            rules: Vec::new(),
            env: Vec::new(),
            unknown: Vec::new(),
            errors: Vec::new(),
            sources: Vec::new(),
            read_keys: Default::default(),
        }
    }

    pub fn default_path() -> PathBuf {
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())).join(".config"));
        base.join("ekkisuwm").join("ekkisuwm.conf")
    }

    /// Built-in defaults, then the user's file on top (if it exists).
    pub fn load(path: Option<&Path>) -> Config {
        let mut cfg = Config::empty();
        let mut vars = HashMap::new();
        let user = path.map(Path::to_path_buf).unwrap_or_else(Config::default_path);
        if user.exists() {
            // A user file replaces the default binds instead of adding to them,
            // like Hyprland, but keeps default values for keys it omits.
            cfg.parse_text(DEFAULT_CONFIG, &mut vars, Path::new("."));
            cfg.binds.clear();
            cfg.mouse_binds.clear();
            cfg.exec_once.clear();
            cfg.rules.clear();
            cfg.parse_file(&user, &mut vars, 0);
        } else {
            cfg.parse_text(DEFAULT_CONFIG, &mut vars, Path::new("."));
        }
        cfg
    }

    /// One `key = value` applied on top of the running config, like
    /// `hyprctl keyword`. Gone on the next reload, as in Hyprland.
    pub fn keyword(&mut self, key: &str, value: &str) -> Result<(), String> {
        let (errors, unknown) = (self.errors.len(), self.unknown.len());
        let previous = self.values.get(key).cloned();
        let mut vars = HashMap::new();
        self.statement(&format!("{key} = {value}"), &[], &mut vars, Path::new("."), 0, 0);
        // A plain value the WM never reads and no config set is a typo.
        if previous.is_none() && self.values.contains_key(key) && !self.read_keys.borrow().contains(key) {
            self.values.remove(key);
            return Err(format!("unknown keyword {key}"));
        }
        if self.errors.len() > errors {
            return Err(self.errors.split_off(errors).join("; "));
        }
        if self.unknown.len() > unknown {
            self.unknown.truncate(unknown);
            return Err(format!("unknown keyword {key}"));
        }
        Ok(())
    }

    pub fn parse_str(text: &str) -> Config {
        let mut cfg = Config::empty();
        let mut vars = HashMap::new();
        cfg.parse_text(text, &mut vars, Path::new("."));
        cfg
    }

    fn parse_file(&mut self, path: &Path, vars: &mut HashMap<String, String>, depth: u32) {
        if depth > 8 {
            return;
        }
        match std::fs::read_to_string(path) {
            Ok(text) => {
                self.sources.push(path.to_path_buf());
                let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
                self.parse_text_depth(&text, vars, &dir, depth);
            }
            Err(error) => self.errors.push(format!("{}: {error}", path.display())),
        }
    }

    fn parse_text(&mut self, text: &str, vars: &mut HashMap<String, String>, dir: &Path) {
        self.parse_text_depth(text, vars, dir, 0);
    }

    fn parse_text_depth(&mut self, text: &str, vars: &mut HashMap<String, String>, dir: &Path, depth: u32) {
        let mut stack: Vec<String> = Vec::new();
        for (number, raw) in text.lines().enumerate() {
            // `##` escapes a literal '#', anything after a single '#' is a comment.
            let line = match raw.replace("##", "\u{1}").split('#').next() {
                Some(l) => l.replace('\u{1}', "#"),
                None => String::new(),
            };
            let mut line = line.trim().to_string();
            while !line.is_empty() {
                if line == "}" || line.starts_with('}') {
                    stack.pop();
                    line = line[1..].trim().to_string();
                    continue;
                }
                if let Some(name) = line.strip_suffix('{') {
                    let name = name.trim();
                    stack.push(name.to_string());
                    line.clear();
                    continue;
                }
                // `shadow { enabled = true; range = 4 }` on one line.
                if let Some(open) = line.find('{') {
                    if !line[..open].contains('=') {
                        stack.push(line[..open].trim().to_string());
                        line = line[open + 1..].trim().to_string();
                        continue;
                    }
                }
                let (statement, rest) = match line.find([';', '}']) {
                    Some(i) if line.as_bytes()[i] == b';' => (line[..i].to_string(), line[i + 1..].trim().to_string()),
                    Some(i) => (line[..i].to_string(), line[i..].trim().to_string()),
                    None => (line.clone(), String::new()),
                };
                self.statement(statement.trim(), &stack, vars, dir, depth, number + 1);
                line = rest;
            }
        }
    }

    fn statement(
        &mut self,
        text: &str,
        stack: &[String],
        vars: &mut HashMap<String, String>,
        dir: &Path,
        depth: u32,
        number: usize,
    ) {
        if text.is_empty() {
            return;
        }
        let Some(eq) = text.find('=') else {
            self.errors.push(format!("line {number}: expected key = value: {text}"));
            return;
        };
        let key = text[..eq].trim();
        let mut value = text[eq + 1..].trim().to_string();
        if let Some(name) = key.strip_prefix('$') {
            let value = substitute(&value, vars);
            vars.insert(name.to_string(), value);
            return;
        }
        value = substitute(&value, vars);
        let mut path: Vec<&str> = stack.iter().map(String::as_str).collect();
        path.push(key);
        let full = path.join(":");
        let leaf = key;
        match leaf {
            "source" => {
                let expanded = expand_home(&value);
                let p = if Path::new(&expanded).is_absolute() { PathBuf::from(expanded) } else { dir.join(expanded) };
                self.parse_file(&p, vars, depth + 1);
            }
            "exec-once" => self.exec_once.push(value),
            "exec" => self.exec.push(value),
            "env" => {
                let mut it = value.splitn(2, ',');
                if let (Some(k), Some(v)) = (it.next(), it.next()) {
                    self.env.push((k.trim().into(), v.trim().into()));
                }
            }
            "bezier" => {
                let parts: Vec<&str> = value.split(',').map(str::trim).collect();
                let nums: Vec<f32> = parts.iter().skip(1).filter_map(|v| v.parse().ok()).collect();
                if parts.len() == 5 && nums.len() == 4 {
                    self.beziers.insert(parts[0].into(), Bezier { x1: nums[0], y1: nums[1], x2: nums[2], y2: nums[3] });
                } else {
                    self.errors.push(format!("line {number}: bad bezier {value}"));
                }
            }
            "animation" => {
                let parts: Vec<&str> = value.split(',').map(str::trim).collect();
                if parts.len() >= 2 {
                    let on = matches!(parts[1], "1" | "yes" | "true" | "on");
                    let speed = parts.get(2).and_then(|v| v.parse().ok()).unwrap_or(8.0);
                    let curve = parts.get(3).unwrap_or(&"default").to_string();
                    let style = parts.get(4).unwrap_or(&"").to_string();
                    self.animations.insert(parts[0].into(), (on, speed, curve, style));
                }
            }
            k if k.starts_with("bind") => {
                let flags = &k[4..];
                let parts: Vec<&str> = value.splitn(4, ',').map(str::trim).collect();
                if parts.len() < 3 {
                    self.errors.push(format!("line {number}: bad bind {value}"));
                    return;
                }
                let bind = Bind {
                    mods: parse_mods(parts[0]),
                    key: parts[1].to_string(),
                    dispatcher: parts[2].to_string(),
                    arg: parts.get(3).unwrap_or(&"").to_string(),
                };
                if flags.contains('m') {
                    self.mouse_binds.push(bind);
                } else {
                    self.binds.push(bind);
                }
            }
            "windowrule" | "windowrulev2" => {
                let mut parts = value.splitn(2, ',');
                let effect = parts.next().unwrap_or("").trim().to_string();
                let rest = parts.next().unwrap_or("").trim();
                let mut matchers = Vec::new();
                for m in rest.split(',') {
                    let m = m.trim();
                    if let Some((field, pattern)) = m.split_once(':') {
                        matchers.push((field.trim().to_string(), pattern.trim().to_string()));
                    } else if !m.is_empty() {
                        // v1 syntax: `windowrule = float, ^(pavucontrol)$`
                        matchers.push(("class".into(), m.to_string()));
                    }
                }
                self.rules.push(Rule { effect, matchers });
            }
            _ => {
                self.values.insert(full, value);
            }
        }
    }

    // -- typed getters ----------------------------------------------------

    pub fn str(&self, key: &str) -> Option<&str> {
        self.read_keys.borrow_mut().insert(key.to_string());
        self.values.get(key).map(String::as_str)
    }

    pub fn int(&self, key: &str, default: i32) -> i32 {
        self.str(key).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<f32>().ok()).map(|v| v as i32).unwrap_or(default)
    }

    pub fn float(&self, key: &str, default: f32) -> f32 {
        self.str(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    pub fn bool(&self, key: &str, default: bool) -> bool {
        match self.str(key).map(|v| v.to_ascii_lowercase()) {
            Some(v) if matches!(v.as_str(), "1" | "yes" | "true" | "on") => true,
            Some(v) if matches!(v.as_str(), "0" | "no" | "false" | "off") => false,
            _ => default,
        }
    }

    pub fn color(&self, key: &str, default: u32) -> u32 {
        self.str(key).and_then(parse_color).unwrap_or(default)
    }

    pub fn gradient(&self, key: &str, default: Gradient) -> Gradient {
        self.str(key).and_then(parse_gradient).unwrap_or(default)
    }

    /// Resolve an animation through Hyprland's inheritance tree.
    pub fn anim(&self, name: &str) -> Spec {
        let globally = self.bool("animations:enabled", true);
        let mut current = name;
        loop {
            if let Some((on, speed, curve, style)) = self.animations.get(current) {
                let curve = self.beziers.get(curve).copied().unwrap_or(self.beziers["default"]);
                let mut spec = Spec::new(*speed, curve, style);
                spec.enabled = *on && globally;
                // A leaf with no style inherits its parent's (windowsOut keeps popin).
                if spec.style.is_empty() && current != name {
                    spec.style.clear();
                }
                if spec.style.is_empty() {
                    if let Some(parent_style) = self.inherited_style(name) {
                        spec.style = parent_style;
                    }
                }
                return spec;
            }
            match anim_parent(current) {
                Some(parent) => current = parent,
                None => {
                    let mut spec = Spec::new(8.0, self.beziers["default"], "");
                    spec.enabled = globally;
                    return spec;
                }
            }
        }
    }

    fn inherited_style(&self, name: &str) -> Option<String> {
        let mut current = name;
        loop {
            if let Some((_, _, _, style)) = self.animations.get(current) {
                if !style.is_empty() {
                    return Some(style.clone());
                }
            }
            current = anim_parent(current)?;
        }
    }

    /// Effects of every matching window rule, in file order.
    pub fn rules_for(&self, class: &str, title: &str, floating: bool) -> Vec<String> {
        let mut out = Vec::new();
        for rule in &self.rules {
            let all = rule.matchers.iter().all(|(field, pattern)| match field.as_str() {
                "class" | "initialClass" => pattern_match(pattern, class),
                "title" | "initialTitle" => pattern_match(pattern, title),
                "floating" => (pattern == "1" || pattern == "true") == floating,
                _ => false,
            });
            if all && !rule.matchers.is_empty() {
                out.push(rule.effect.clone());
            }
        }
        out
    }
}

fn substitute(value: &str, vars: &HashMap<String, String>) -> String {
    if !value.contains('$') {
        return value.to_string();
    }
    let mut names: Vec<&String> = vars.keys().collect();
    // Longest first: `$mainModShift` must not be read as `$mainMod` + `Shift`.
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let mut out = value.to_string();
    for name in names {
        out = out.replace(&format!("${name}"), &vars[name]);
    }
    out
}

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    path.to_string()
}

/// The subset of regex window rules use in practice: `^(a|b)$` exact
/// alternatives, `^prefix`, `suffix$`, plain substring, `.*` wildcards.
pub fn pattern_match(pattern: &str, text: &str) -> bool {
    let anchored_start = pattern.starts_with('^');
    let anchored_end = pattern.ends_with('$') && !pattern.ends_with("\\$");
    let mut core = pattern.trim_start_matches('^');
    if anchored_end {
        core = &core[..core.len() - 1];
    }
    let core = core.strip_prefix('(').and_then(|c| c.strip_suffix(')')).unwrap_or(core);
    core.split('|').any(|alt| {
        let alt = alt.replace("\\.", ".");
        if alt.contains(".*") {
            let pieces: Vec<&str> = alt.split(".*").collect();
            let mut pos = 0;
            for (i, piece) in pieces.iter().enumerate() {
                if piece.is_empty() {
                    continue;
                }
                match text[pos..].find(piece) {
                    Some(found) => {
                        if i == 0 && anchored_start && found != 0 {
                            return false;
                        }
                        pos += found + piece.len();
                    }
                    None => return false,
                }
            }
            return !anchored_end || pieces.last().map(|p| p.is_empty() || text.ends_with(p)).unwrap_or(true);
        }
        match (anchored_start, anchored_end) {
            (true, true) => text == alt,
            (true, false) => text.starts_with(&alt),
            (false, true) => text.ends_with(&alt),
            (false, false) => text.contains(&alt),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_changes_known_keys_and_rejects_typos() {
        let mut cfg = Config::parse_str(DEFAULT_CONFIG);
        let _ = cfg.int("general:gaps_out", 20); // the WM reads it at startup
        let _ = cfg.int("ekkisu:not_in_defaults", 0);

        assert!(cfg.keyword("general:gaps_out", "42").is_ok());
        assert_eq!(cfg.int("general:gaps_out", 0), 42);
        // Read by the WM but absent from the file: still a valid key.
        assert!(cfg.keyword("ekkisu:not_in_defaults", "1").is_ok());

        assert!(cfg.keyword("general:gapz_out", "1").is_err());
        assert!(cfg.str("general:gapz_out").is_none());

        let binds = cfg.binds.len();
        assert!(cfg.keyword("bind", "SUPER, F9, exec, true").is_ok());
        assert_eq!(cfg.binds.len(), binds + 1);
    }

    const SAMPLE: &str = r#"
$mainMod = SUPER
general {
    gaps_in = 5
    gaps_out = 20
    col.active_border = rgba(33ccffee) rgba(00ff99ee) 45deg
    layout = dwindle
}
decoration {
    rounding = 10
    shadow { enabled = true; range = 4 }
}
animations {
    bezier = myBezier, 0.05, 0.9, 0.1, 1.05
    animation = windows, 1, 7, myBezier
    animation = windowsOut, 1, 7, default, popin 80%
    animation = workspaces, 1, 6, default
}
bind = $mainMod, Q, exec, kitty # comment
bind = $mainMod SHIFT, 1, movetoworkspace, 1
bindm = $mainMod, mouse:272, movewindow
windowrulev2 = float, class:^(pavucontrol|blueman-manager)$
general:border_size = 3
"#;

    #[test]
    fn parses_hyprland_syntax() {
        let c = Config::parse_str(SAMPLE);
        assert_eq!(c.int("general:gaps_in", 0), 5);
        assert_eq!(c.int("general:border_size", 0), 3);
        assert_eq!(c.int("decoration:shadow:range", 0), 4);
        assert!(c.bool("decoration:shadow:enabled", false));
        let g = c.gradient("general:col.active_border", Gradient { a: 0, b: 0, angle: 0.0 });
        assert_eq!(g, Gradient { a: 0xee33ccff, b: 0xee00ff99, angle: 45.0 });
        assert_eq!(c.binds.len(), 2);
        assert_eq!(c.binds[0].mods, MOD_SUPER);
        assert_eq!(c.binds[0].arg, "kitty");
        assert_eq!(c.binds[1].mods, MOD_SUPER | MOD_SHIFT);
        assert_eq!(c.mouse_binds[0].key, "mouse:272");
    }

    #[test]
    fn animation_tree_inherits() {
        let c = Config::parse_str(SAMPLE);
        let moved = c.anim("windowsMove");
        assert_eq!(moved.speed, 7.0);
        assert_eq!(moved.curve, c.beziers["myBezier"]);
        assert_eq!(c.anim("windowsOut").popin_scale(), Some(0.8));
        assert_eq!(c.anim("workspacesIn").speed, 6.0);
        assert_eq!(c.anim("fadeIn").speed, 8.0); // global default
    }

    #[test]
    fn window_rules_match() {
        let c = Config::parse_str(SAMPLE);
        assert_eq!(c.rules_for("pavucontrol", "Volume", false), vec!["float".to_string()]);
        assert!(c.rules_for("kitty", "x", false).is_empty());
        assert!(pattern_match("^(steam_app_.*)$", "steam_app_1091500"));
        assert!(pattern_match("Firefox", "Mozilla Firefox"));
    }

    #[test]
    fn default_config_parses_cleanly() {
        let c = Config::parse_str(DEFAULT_CONFIG);
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert!(!c.binds.is_empty());
    }
}
