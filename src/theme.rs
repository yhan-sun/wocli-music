use ratatui::style::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub bg: Color,
    pub fg: Color,
    pub dim: Color,
    pub accent: Color,
    pub panel: Color,
    pub selected: Color,
    pub bad: Color,
    pub border: Color,
}

#[derive(Clone, Copy, Debug)]
pub struct ThemeDefinition {
    pub id: &'static str,
    pub name: &'static str,
    pub theme: Theme,
}

pub const THEMES: &[ThemeDefinition] = &[
    ThemeDefinition {
        id: "default",
        name: "默认 · 墨黑暖金 (Obsidian)",
        theme: Theme {
            bg: Color::Rgb(12, 13, 16),
            fg: Color::Rgb(238, 235, 228),
            dim: Color::Rgb(138, 140, 148),
            accent: Color::Rgb(245, 184, 96),
            panel: Color::Rgb(22, 24, 29),
            selected: Color::Rgb(39, 34, 28),
            bad: Color::Rgb(238, 119, 108),
            border: Color::Rgb(53, 55, 64),
        },
    },
    ThemeDefinition {
        id: "transparent",
        name: "原生透明 (Transparent)",
        theme: Theme {
            bg: Color::Reset,
            fg: Color::Reset,
            dim: Color::DarkGray,
            accent: Color::Cyan,
            panel: Color::Reset,
            selected: Color::Indexed(237),
            bad: Color::LightRed,
            border: Color::DarkGray,
        },
    },
    ThemeDefinition {
        id: "catppuccin",
        name: "Catppuccin Mocha",
        theme: Theme {
            bg: Color::Rgb(30, 30, 46),
            fg: Color::Rgb(205, 214, 244),
            dim: Color::Rgb(147, 153, 178),
            accent: Color::Rgb(137, 180, 250),
            panel: Color::Rgb(24, 24, 37),
            selected: Color::Rgb(69, 71, 90),
            bad: Color::Rgb(243, 139, 168),
            border: Color::Rgb(69, 71, 90),
        },
    },
    ThemeDefinition {
        id: "tokyo-night",
        name: "Tokyo Night",
        theme: Theme {
            bg: Color::Rgb(26, 27, 38),
            fg: Color::Rgb(192, 202, 245),
            dim: Color::Rgb(86, 95, 137),
            accent: Color::Rgb(122, 162, 247),
            panel: Color::Rgb(22, 22, 30),
            selected: Color::Rgb(41, 46, 66),
            bad: Color::Rgb(247, 118, 142),
            border: Color::Rgb(51, 59, 92),
        },
    },
    ThemeDefinition {
        id: "nord",
        name: "Nord Arctic",
        theme: Theme {
            bg: Color::Rgb(46, 52, 64),
            fg: Color::Rgb(236, 239, 244),
            dim: Color::Rgb(129, 161, 193),
            accent: Color::Rgb(136, 192, 208),
            panel: Color::Rgb(59, 66, 82),
            selected: Color::Rgb(67, 76, 94),
            bad: Color::Rgb(191, 97, 106),
            border: Color::Rgb(76, 86, 106),
        },
    },
    ThemeDefinition {
        id: "gruvbox",
        name: "Gruvbox Dark",
        theme: Theme {
            bg: Color::Rgb(40, 40, 40),
            fg: Color::Rgb(235, 219, 178),
            dim: Color::Rgb(146, 131, 116),
            accent: Color::Rgb(250, 189, 47),
            panel: Color::Rgb(50, 48, 47),
            selected: Color::Rgb(80, 73, 69),
            bad: Color::Rgb(251, 73, 52),
            border: Color::Rgb(80, 73, 69),
        },
    },
    ThemeDefinition {
        id: "dracula",
        name: "Dracula Dark",
        theme: Theme {
            bg: Color::Rgb(40, 42, 54),
            fg: Color::Rgb(248, 248, 242),
            dim: Color::Rgb(98, 114, 164),
            accent: Color::Rgb(189, 147, 249),
            panel: Color::Rgb(33, 34, 44),
            selected: Color::Rgb(68, 71, 90),
            bad: Color::Rgb(255, 85, 85),
            border: Color::Rgb(68, 71, 90),
        },
    },
];

impl Default for Theme {
    fn default() -> Self {
        THEMES[0].theme
    }
}

impl Theme {
    pub fn from_id(id: &str) -> Self {
        match id.to_ascii_lowercase().replace('_', "-").as_str() {
            "transparent" | "ghost" | "none" => THEMES[1].theme,
            "catppuccin" | "catppuccin-mocha" | "mocha" => THEMES[2].theme,
            "tokyo-night" | "tokyonight" => THEMES[3].theme,
            "nord" => THEMES[4].theme,
            "gruvbox" | "gruvbox-dark" => THEMES[5].theme,
            "dracula" => THEMES[6].theme,
            _ => THEMES[0].theme,
        }
    }

    pub fn normalize_id(id: &str) -> &'static str {
        match id.to_ascii_lowercase().replace('_', "-").as_str() {
            "transparent" | "ghost" | "none" => "transparent",
            "catppuccin" | "catppuccin-mocha" | "mocha" => "catppuccin",
            "tokyo-night" | "tokyonight" => "tokyo-night",
            "nord" => "nord",
            "gruvbox" | "gruvbox-dark" => "gruvbox",
            "dracula" => "dracula",
            _ => "default",
        }
    }

    pub fn is_valid(id: &str) -> bool {
        matches!(
            id.to_ascii_lowercase().replace('_', "-").as_str(),
            "default"
                | "emerald"
                | "transparent"
                | "ghost"
                | "none"
                | "catppuccin"
                | "catppuccin-mocha"
                | "mocha"
                | "tokyo-night"
                | "tokyonight"
                | "nord"
                | "gruvbox"
                | "gruvbox-dark"
                | "dracula"
        )
    }

    pub fn name_of(id: &str) -> &'static str {
        let norm = Self::normalize_id(id);
        THEMES
            .iter()
            .find(|t| t.id == norm)
            .map(|t| t.name)
            .unwrap_or(THEMES[0].name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_from_id_resolves_all_presets() {
        assert_eq!(Theme::normalize_id("default"), "default");
        assert_eq!(Theme::normalize_id("emerald"), "default");
        assert_eq!(Theme::normalize_id("transparent"), "transparent");
        assert_eq!(Theme::normalize_id("ghost"), "transparent");
        assert_eq!(Theme::normalize_id("catppuccin"), "catppuccin");
        assert_eq!(Theme::normalize_id("mocha"), "catppuccin");
        assert_eq!(Theme::normalize_id("tokyo_night"), "tokyo-night");
        assert_eq!(Theme::normalize_id("nord"), "nord");
        assert_eq!(Theme::normalize_id("gruvbox"), "gruvbox");
        assert_eq!(Theme::normalize_id("dracula"), "dracula");
        assert_eq!(Theme::normalize_id("unknown"), "default");
    }

    #[test]
    fn transparent_theme_uses_color_reset() {
        let theme = Theme::from_id("transparent");
        assert_eq!(theme.bg, Color::Reset);
        assert_eq!(theme.fg, Color::Reset);
    }
}
