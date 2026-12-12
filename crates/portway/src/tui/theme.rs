//! Terminal palettes, by role. The named themes keep their web console ids,
//! but use colors tuned for dense text, selected rows and stacked block charts.

use ratatui::style::{Color, Modifier, Style};

/// Request rows put several different units side by side. Keep their colors
/// independent of the summary, chart fills and warning indicators.
#[derive(Debug, PartialEq, Eq)]
pub struct EventColors {
    pub model: Color,
    pub raw: Color,
    pub wire: Color,
    pub saving: Color,
    pub duration: Color,
    pub ttfb: Color,
    pub rate: Color,
}

/// Each token count and its charge share a color in both usage views.
#[derive(Debug, PartialEq, Eq)]
pub struct UsageColors {
    pub model: Color,
    pub input: Color,
    pub read: Color,
    pub write: Color,
    pub output: Color,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Theme {
    /// What `portway.tui` calls it.
    pub id: &'static str,
    pub name: &'static str,
    /// Behind the panes, and behind a popup over them.
    pub surface: Color,
    pub raised: Color,
    pub border: Color,
    /// Text with no role of its own, and text that only labels another.
    pub text: Color,
    pub dim: Color,
    /// The chrome a reader acts on: keys, popup borders, the window in force.
    pub accent: Color,
    pub on_accent: Color,
    /// Chart series for the original body and the bytes that actually left.
    pub raw: Color,
    pub wire: Color,
    pub good: Color,
    /// The console's warning color, including slow or interrupted requests.
    pub time: Color,
    pub bad: Color,
    pub model: Color,
    pub events: EventColors,
    pub usage: UsageColors,
    /// Behind a highlighted line, on the surface and on a popup. `None` for a
    /// theme that paints no background, where the line is reversed instead.
    pub select: Option<Color>,
    pub select_raised: Option<Color>,
}

/// Inherit the terminal's foreground and background. Only warnings and
/// failures need a hue from its ANSI palette.
pub static TERMINAL: Theme = Theme {
    id: "terminal",
    name: "Terminal",
    surface: Color::Reset,
    raised: Color::Reset,
    border: Color::DarkGray,
    text: Color::Reset,
    dim: Color::DarkGray,
    accent: Color::Reset,
    on_accent: Color::Reset,
    raw: Color::DarkGray,
    wire: Color::Reset,
    good: Color::Reset,
    time: Color::Yellow,
    bad: Color::Red,
    model: Color::Reset,
    events: EventColors {
        model: Color::Reset,
        raw: Color::DarkGray,
        wire: Color::Reset,
        saving: Color::Reset,
        duration: Color::DarkGray,
        ttfb: Color::Reset,
        rate: Color::Reset,
    },
    usage: UsageColors {
        model: Color::Reset,
        input: Color::Reset,
        read: Color::Reset,
        write: Color::Reset,
        output: Color::Reset,
    },
    select: None,
    select_raised: None,
};

/// Truecolor themes in picker order. Only the first has an ANSI fallback.
pub static THEMES: [&Theme; 9] = [
    &TERMINAL_RGB,
    &WALNUT,
    &PORTWAY_DARK,
    &CATPPUCCIN_MOCHA,
    &CATPPUCCIN_LATTE,
    &TOKYO_NIGHT,
    &NORD,
    &DRACULA,
    &GRUVBOX,
];

/// A single accent family for the summary. Wire bars use the brighter UI accent,
/// savings use a quieter shade, and models have the same ink as other values.
/// Both selection grounds are chosen for contrast with every text color.
struct Palette {
    surface: u32,
    raised: u32,
    border: u32,
    text: u32,
    dim: u32,
    accent: u32,
    good: u32,
    raw: u32,
    warn: u32,
    bad: u32,
    select: u32,
    select_raised: u32,
    events: EventColors,
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const fn palette(id: &'static str, name: &'static str, p: Palette) -> Theme {
    Theme {
        id,
        name,
        surface: rgb(p.surface),
        raised: rgb(p.raised),
        border: rgb(p.border),
        text: rgb(p.text),
        dim: rgb(p.dim),
        accent: rgb(p.accent),
        on_accent: rgb(p.surface),
        raw: rgb(p.raw),
        wire: rgb(p.accent),
        good: rgb(p.good),
        time: rgb(p.warn),
        bad: rgb(p.bad),
        model: rgb(p.text),
        usage: UsageColors {
            model: p.events.model,
            input: p.events.duration,
            read: p.events.saving,
            write: p.events.ttfb,
            output: p.events.rate,
        },
        events: p.events,
        select: Some(rgb(p.select)),
        select_raised: Some(rgb(p.select_raised)),
    }
}

pub static TERMINAL_RGB: Theme = palette(
    "terminal",
    "Terminal",
    Palette {
        surface: 0x151a19,
        raised: 0x202725,
        border: 0x384540,
        text: 0xdfe9e5,
        dim: 0xa6b8b2,
        accent: 0x9bd7bc,
        good: 0x91cbb3,
        raw: 0x5c7269,
        warn: 0xf2bd81,
        bad: 0xfb968f,
        select: 0x2a4037,
        select_raised: 0x30443d,
        events: EventColors {
            model: rgb(0xb4d4be),
            raw: rgb(0xa1b5ae),
            wire: rgb(0xe1ece8),
            saving: rgb(0xa4cfb1),
            duration: rgb(0xa8bfcf),
            ttfb: rgb(0xe6c58e),
            rate: rgb(0xc8bbdf),
        },
    },
);

pub static WALNUT: Theme = palette(
    "walnut",
    "Walnut",
    Palette {
        surface: 0x1d1916,
        raised: 0x29231e,
        border: 0x51463c,
        text: 0xeee4d4,
        dim: 0xb5a592,
        accent: 0xf0c286,
        good: 0xe5b677,
        raw: 0x796954,
        warn: 0xffa078,
        bad: 0xff8689,
        select: 0x403327,
        select_raised: 0x46382a,
        events: EventColors {
            model: rgb(0xd4b8a5),
            raw: rgb(0xa99f94),
            wire: rgb(0xf0e6d6),
            saving: rgb(0xb2c49d),
            duration: rgb(0xb4bccb),
            ttfb: rgb(0xe5b677),
            rate: rgb(0xd6c0df),
        },
    },
);

pub static PORTWAY_DARK: Theme = palette(
    "portway-dark",
    "Portway Dark",
    Palette {
        surface: 0x10141b,
        raised: 0x1a212d,
        border: 0x354258,
        text: 0xe0e6f2,
        dim: 0xa0aec3,
        accent: 0xa5c6ff,
        good: 0x90b9f9,
        raw: 0x5b6a85,
        warn: 0xf2bd82,
        bad: 0xff938d,
        select: 0x253753,
        select_raised: 0x2c3d59,
        events: EventColors {
            model: rgb(0xb4caf1),
            raw: rgb(0x9daec5),
            wire: rgb(0xe4eaf5),
            saving: rgb(0x94c9b5),
            duration: rgb(0xabbace),
            ttfb: rgb(0xecb883),
            rate: rgb(0xc3b3e6),
        },
    },
);

pub static CATPPUCCIN_MOCHA: Theme = palette(
    "catppuccin-mocha",
    "Catppuccin Mocha",
    Palette {
        surface: 0x1e1e2e,
        raised: 0x2a293e,
        border: 0x494862,
        text: 0xe0def7,
        dim: 0xb3b0cd,
        accent: 0xd8bcff,
        good: 0xc5a9ee,
        raw: 0x706882,
        warn: 0xf9d4a4,
        bad: 0xf899b3,
        select: 0x403554,
        select_raised: 0x473b5a,
        events: EventColors {
            model: rgb(0xd6bfea),
            raw: rgb(0xadaac3),
            wire: rgb(0xe5e1f7),
            saving: rgb(0xaed4b6),
            duration: rgb(0xb1c3df),
            ttfb: rgb(0xeac18f),
            rate: rgb(0xe3b4d0),
        },
    },
);

pub static CATPPUCCIN_LATTE: Theme = palette(
    "catppuccin-latte",
    "Catppuccin Latte",
    Palette {
        surface: 0xf6f4fb,
        raised: 0xece9f3,
        border: 0xc5bfd7,
        text: 0x39384f,
        dim: 0x59546e,
        accent: 0x4f2d7a,
        good: 0x5e3e8c,
        raw: 0x9087a5,
        warn: 0x803f0c,
        bad: 0x9a253f,
        select: 0xdfd5ef,
        select_raised: 0xd9cfe9,
        events: EventColors {
            model: rgb(0x66457e),
            raw: rgb(0x5c566e),
            wire: rgb(0x35354d),
            saving: rgb(0x36644e),
            duration: rgb(0x435b79),
            ttfb: rgb(0x783e10),
            rate: rgb(0x7b3d69),
        },
    },
);

pub static TOKYO_NIGHT: Theme = palette(
    "tokyo-night",
    "Tokyo Night",
    Palette {
        surface: 0x161828,
        raised: 0x20253a,
        border: 0x394165,
        text: 0xd5defa,
        dim: 0xa3aed0,
        accent: 0x98d7fa,
        good: 0x8cc9ee,
        raw: 0x566e92,
        warn: 0xffc48e,
        bad: 0xff97a4,
        select: 0x263b58,
        select_raised: 0x2a425c,
        events: EventColors {
            model: rgb(0xa6c4ee),
            raw: rgb(0xa5afca),
            wire: rgb(0xdfe7ff),
            saving: rgb(0x92cbb7),
            duration: rgb(0xb1bedf),
            ttfb: rgb(0xe8ba85),
            rate: rgb(0xc9b3ef),
        },
    },
);

pub static NORD: Theme = palette(
    "nord",
    "Nord",
    Palette {
        surface: 0x252e3a,
        raised: 0x303b49,
        border: 0x4d5d70,
        text: 0xe8eff5,
        dim: 0xbbc8d4,
        accent: 0xb3e4ea,
        good: 0xa4dce2,
        raw: 0x637b8a,
        warn: 0xf2ca91,
        bad: 0xffa79f,
        select: 0x344554,
        select_raised: 0x3b4d60,
        events: EventColors {
            model: rgb(0xb2d5db),
            raw: rgb(0xa8bac9),
            wire: rgb(0xeff4f9),
            saving: rgb(0xafcfa0),
            duration: rgb(0xb5c2da),
            ttfb: rgb(0xedc594),
            rate: rgb(0xd0bad5),
        },
    },
);

pub static DRACULA: Theme = palette(
    "dracula",
    "Dracula",
    Palette {
        surface: 0x211f2d,
        raised: 0x2c293b,
        border: 0x4c455f,
        text: 0xefe8f7,
        dim: 0xc0b4ce,
        accent: 0xf7bad8,
        good: 0xe6a8cc,
        raw: 0x80677f,
        warn: 0xf7cd91,
        bad: 0xff9699,
        select: 0x49334b,
        select_raised: 0x50394f,
        events: EventColors {
            model: rgb(0xe4b5ca),
            raw: rgb(0xb5abc0),
            wire: rgb(0xf5edf8),
            saving: rgb(0xa3cfb8),
            duration: rgb(0xafc5db),
            ttfb: rgb(0xeec58c),
            rate: rgb(0xccb8ea),
        },
    },
);

pub static GRUVBOX: Theme = palette(
    "gruvbox",
    "Gruvbox",
    Palette {
        surface: 0x24231e,
        raised: 0x2e2d25,
        border: 0x504d3c,
        text: 0xece2c8,
        dim: 0xc1b7a0,
        accent: 0xd3d79e,
        good: 0xc0ca8f,
        raw: 0x75765b,
        warn: 0xf5b779,
        bad: 0xff998b,
        select: 0x40422c,
        select_raised: 0x44452e,
        events: EventColors {
            model: rgb(0xe0c4a5),
            raw: rgb(0xb3ab95),
            wire: rgb(0xf2e7ca),
            saving: rgb(0xb8ce99),
            duration: rgb(0xa9bfc1),
            ttfb: rgb(0xecc081),
            rate: rgb(0xd9b5cd),
        },
    },
);

fn truecolor(colorterm: Option<&str>) -> bool {
    colorterm.is_some_and(|value| {
        value.eq_ignore_ascii_case("truecolor") || value.eq_ignore_ascii_case("24bit")
    })
}

/// The terminal selection follows the current session, even if saved on a
/// different machine. Explicit named palettes always request RGB.
fn themes_for(colorterm: Option<&str>) -> [&'static Theme; THEMES.len()] {
    let mut themes = THEMES;
    if !truecolor(colorterm) {
        themes[0] = &TERMINAL;
    }
    themes
}

pub(super) fn available() -> [&'static Theme; THEMES.len()] {
    themes_for(std::env::var("COLORTERM").ok().as_deref())
}

pub fn find(id: &str) -> Option<&'static Theme> {
    available().into_iter().find(|theme| theme.id == id)
}

/// What a dashboard with no theme saved starts in.
pub fn fallback(colorterm: Option<&str>) -> &'static Theme {
    if truecolor(colorterm) {
        &CATPPUCCIN_MOCHA
    } else {
        &TERMINAL
    }
}

fn highlight(select: Option<Color>) -> Style {
    match select {
        Some(select) => Style::new().bg(select),
        None => Style::new().add_modifier(Modifier::REVERSED),
    }
}

impl Theme {
    /// The highlighted line of a pane.
    pub fn cursor(&self) -> Style {
        highlight(self.select)
    }

    /// The highlighted line of a popup's list.
    pub fn raised_cursor(&self) -> Style {
        highlight(self.select_raised)
    }

    /// A pane's title, on its top border.
    pub fn title(&self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// A key a hint names: a chip on the raised ground, where the theme
    /// paints one.
    pub fn key(&self) -> Style {
        Style::new().fg(self.accent).bg(self.raised)
    }

    /// The one option in force among several, set on the accent.
    pub fn chosen(&self) -> Style {
        let style = Style::new().add_modifier(Modifier::BOLD);
        match self.select {
            Some(_) => style.fg(self.on_accent).bg(self.accent),
            None => style.fg(self.accent).add_modifier(Modifier::REVERSED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_themes_keep_the_console_ids_and_names() {
        let source = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/webui/static/js/themes.js"
        ))
        .unwrap();
        for theme in &THEMES[2..] {
            let entry = format!("theme(\"{}\", \"{}\",", theme.id, theme.name);
            assert!(source.contains(&entry), "{}", theme.id);
        }
    }

    #[test]
    fn every_theme_has_its_own_id_and_the_terminals_comes_first() {
        assert_eq!(THEMES[0], &TERMINAL_RGB);
        for (at, theme) in THEMES.iter().enumerate() {
            assert!(
                THEMES[..at].iter().all(|other| other.id != theme.id),
                "{} twice",
                theme.id
            );
        }
    }

    #[test]
    fn a_theme_is_found_by_its_id() {
        assert_eq!(find("nord"), Some(&NORD));
        assert_eq!(find("terminal"), Some(available()[0]));
        assert_eq!(find("Nord"), None);
        assert_eq!(find("solarized-dark"), None, "a console theme left out");
    }

    #[test]
    fn only_a_terminal_that_says_it_draws_24_bit_color_starts_in_one() {
        for said in ["truecolor", "24bit", "TrueColor"] {
            assert_eq!(themes_for(Some(said))[0], &TERMINAL_RGB);
            assert_eq!(fallback(Some(said)), &CATPPUCCIN_MOCHA, "{said}");
        }
        for said in [None, Some(""), Some("256color"), Some("yes")] {
            assert_eq!(themes_for(said)[0], &TERMINAL);
            assert_eq!(fallback(said), &TERMINAL, "{said:?}");
        }
    }

    fn luminance(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            panic!("expected truecolor, got {color:?}");
        };
        let linear = |byte: u8| {
            let c = f64::from(byte) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }

    #[test]
    fn text_and_stacked_bars_keep_their_contrast() {
        for t in THEMES {
            let check = |a, b, minimum| {
                let (x, y) = (luminance(a), luminance(b));
                let contrast = (x.max(y) + 0.05) / (x.min(y) + 0.05);
                assert!(contrast >= minimum, "{} {a} on {b}: {contrast:.2}", t.id);
            };
            for bg in [
                t.surface,
                t.raised,
                t.select.unwrap(),
                t.select_raised.unwrap(),
            ] {
                for fg in [t.text, t.dim, t.accent, t.good, t.time, t.bad] {
                    check(fg, bg, 4.5);
                }
            }
            check(t.on_accent, t.accent, 4.5);
            let e = &t.events;
            for fg in [e.model, e.raw, e.wire, e.saving, e.duration, e.ttfb, e.rate] {
                check(fg, t.surface, 4.5);
                check(fg, t.select.unwrap(), 4.5);
            }
            let u = &t.usage;
            for fg in [u.model, u.input, u.read, u.write, u.output] {
                check(fg, t.surface, 4.5);
                check(fg, t.raised, 4.5);
            }
            check(t.raw, t.surface, 3.0);
            check(t.wire, t.surface, 3.0);
            check(t.wire, t.raw, 3.0);
        }
        assert_eq!(TERMINAL.cursor(), TERMINAL.raised_cursor());
    }
}
