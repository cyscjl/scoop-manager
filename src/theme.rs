use cpui::{BaseColor, Color, Style, Theme, Ui};

use crate::settings::AppSettings;

pub fn build_dark_theme(settings: &AppSettings) -> Theme {
    let mut base = Theme::dark()
        .with_base_color(BaseColor::Slate)
        .with_accent(settings.accent.color())
        .with_radius(8.0);
    if settings.compact {
        base = base.compact();
    }
    let motion = if settings.enable_motion {
        base.motion
    } else {
        0.0
    };

    Theme {
        background: Color::hex(0x181a1f),
        foreground: Color::hex(0xe5e7eb),
        surface: Color::hex(0x22262f),
        muted: Color::hex(0x282d37),
        muted_foreground: Color::hex(0x858d9d),
        border: Color::hex(0xffffff).alpha(0.065),
        border_strong: Color::hex(0xffffff).alpha(0.14),
        secondary: Color::hex(0x2b303b),
        secondary_foreground: Color::hex(0xe5e7eb),
        radius_lg: 10.0,
        motion,
        ..base
    }
}

pub fn build_light_theme(settings: &AppSettings) -> Theme {
    let mut base = Theme::light()
        .with_base_color(BaseColor::Slate)
        .with_accent(settings.accent.light_color())
        .with_radius(8.0);
    if settings.compact {
        base = base.compact();
    }
    if !settings.enable_motion {
        base.motion = 0.0;
    }
    base
}

pub fn build_themes(settings: &AppSettings) -> (Theme, Theme) {
    (build_light_theme(settings), build_dark_theme(settings))
}

pub fn winc_dark_theme() -> Theme {
    build_dark_theme(&AppSettings::default())
}

pub fn winc_light_theme() -> Theme {
    build_light_theme(&AppSettings::default())
}

pub fn content_bg(t: &Theme) -> Color {
    if t.is_dark() {
        Color::hex(0x1c1f26)
    } else {
        Color::hex(0xf8fafc)
    }
}

pub fn section_header(ui: &mut Ui<'_>, title: &str) {
    ui.row().w_fill().pt(14).pb(6).px(2).children(|ui| {
        ui.text(title).text_sm().muted().font_medium();
    });
}

pub fn row_divider(ui: &mut Ui<'_>) {
    let t = ui.theme();
    ui.container(Style::default().w_fill().h(1).bg(t.border));
}

pub fn card_group(ui: &mut Ui<'_>, children: impl FnOnce(&mut Ui<'_>)) {
    let t = ui.theme();
    let style = Style::column()
        .w_fill()
        .bg(t.surface)
        .border(1, t.border)
        .rounded(t.radius_lg);
    ui.container(style).children(children);
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// Sleek Linear/macOS-style micro-chip with a crisp 5px color dot and soft tinted fill (no harsh border).
pub fn dot_chip(ui: &mut Ui<'_>, text: &str, dark_dot: u32, dark_fg: u32, light_fg: u32) {
    let t = ui.theme();
    let (dot, fg, bg) = if t.is_dark() {
        let d = Color::hex(dark_dot);
        (d, Color::hex(dark_fg), d.alpha(0.11))
    } else {
        let c = Color::hex(light_fg);
        (c, c, c.alpha(0.09))
    };
    let display = truncate_chars(text, 24);
    ui.container(Style::row().px(6).py(1).gap(5).bg(bg).rounded(5))
        .children(|ui| {
            ui.container(Style::default().w(5).h(5).rounded(9999).bg(dot));
            ui.text(&display).text_sm().text_color(fg);
        });
}

pub fn bucket_pill(ui: &mut Ui<'_>, bucket: &str) {
    let lower = bucket.trim().to_ascii_lowercase();
    let (dark_dot, dark_fg, light_fg) = match lower.as_str() {
        "main" => (0x38bdf8, 0x7dd3fc, 0x0284c7),        // Sky Blue
        "extras" => (0xa78bfa, 0xc4b5fd, 0x7c3aed),      // Soft Lavender
        "local" => (0x34d399, 0x6ee7b7, 0x059669),       // Mint Emerald
        "versions" => (0xfbbf24, 0xfcd34d, 0xd97706),    // Warm Amber
        "nerd-fonts" => (0xf472b6, 0xf9a8d4, 0xdb2777),  // Soft Pink
        "java" => (0xfb923c, 0xfdba74, 0xea580c),        // Tangerine
        "games" => (0x22d3ee, 0x67e8f9, 0x0891b2),       // Cyan
        "nonportable" => (0xfb7185, 0xfda4af, 0xe11d48), // Coral Rose
        "php" => (0x818cf8, 0xa5b4fc, 0x4f46e5),         // Periwinkle
        _ => {
            const PALETTE: &[(u32, u32, u32)] = &[
                (0xfb7185, 0xfda4af, 0xe11d48), // Coral Rose
                (0x22d3ee, 0x67e8f9, 0x0891b2), // Cyan
                (0x818cf8, 0xa5b4fc, 0x4f46e5), // Indigo
                (0xe879f9, 0xf0abfc, 0xa21caf), // Orchid
                (0xfb923c, 0xfdba74, 0xea580c), // Tangerine
                (0xa3e635, 0xbef264, 0x4d7c0f), // Lime
            ];
            let hash = lower
                .bytes()
                .fold(5381usize, |acc, b| acc.wrapping_mul(33).wrapping_add(b as usize));
            PALETTE[hash % PALETTE.len()]
        }
    };
    dot_chip(ui, bucket, dark_dot, dark_fg, light_fg);
}

/// Subtle borderless monospace version tag (visually quiet so bucket & update badges stand out).
pub fn version_pill(ui: &mut Ui<'_>, version: &str) {
    let t = ui.theme();
    let (bg, fg) = if t.is_dark() {
        (Color::hex(0xffffff).alpha(0.05), Color::hex(0x9ca3af))
    } else {
        (Color::hex(0x0f172a).alpha(0.05), Color::hex(0x475569))
    };
    let display = truncate_chars(version, 20);
    ui.container(Style::row().px(6).py(1).bg(bg).rounded(5))
        .children(|ui| {
            ui.text(&display).mono().text_sm().text_color(fg);
        });
}

/// Clean borderless monospace disk-size indicator (gently tinted amber only for large apps >= 200 MB).
pub fn size_pill(ui: &mut Ui<'_>, label: &str, bytes: u64) {
    const MB: u64 = 1024 * 1024;
    let t = ui.theme();
    if bytes >= 200 * MB {
        let fg = if t.is_dark() {
            Color::hex(0xfbbf24).alpha(0.85)
        } else {
            Color::hex(0xb45309)
        };
        ui.text(label).mono().text_sm().text_color(fg);
    } else {
        ui.text(label).mono().text_sm().muted();
    }
}
