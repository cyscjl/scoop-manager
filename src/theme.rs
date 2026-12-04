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

pub fn color_pill(ui: &mut Ui<'_>, text: &str, dark_fg: u32, light_fg: u32) {
    let t = ui.theme();
    let (fg, bg, border) = if t.is_dark() {
        let c = Color::hex(dark_fg);
        (c, c.alpha(0.14), c.alpha(0.28))
    } else {
        let c = Color::hex(light_fg);
        (c, c.alpha(0.10), c.alpha(0.24))
    };
    ui.container(
        Style::row()
            .px(8)
            .py(2)
            .bg(bg)
            .border(1, border)
            .rounded(9999),
    )
    .children(|ui| {
        ui.text(text).text_sm().text_color(fg);
    });
}

pub fn bucket_pill(ui: &mut Ui<'_>, bucket: &str) {
    let lower = bucket.trim().to_ascii_lowercase();
    let (dark_fg, light_fg) = match lower.as_str() {
        "main" => (0x60a5fa, 0x2563eb),        // Sky Blue
        "extras" => (0xc084fc, 0x7c3aed),      // Violet
        "local" => (0x34d399, 0x059669),       // Emerald
        "versions" => (0xfbbf24, 0xd97706),    // Amber
        "nerd-fonts" => (0xf472b6, 0xdb2777),  // Pink
        "java" => (0xfb923c, 0xea580c),        // Orange
        "games" => (0x22d3ee, 0x0891b2),       // Cyan
        "nonportable" => (0xfb7185, 0xe11d48), // Rose
        "php" => (0x818cf8, 0x4f46e5),         // Indigo
        _ => {
            const PALETTE: &[(u32, u32)] = &[
                (0x22d3ee, 0x0891b2), // Cyan
                (0x818cf8, 0x4f46e5), // Indigo
                (0xe879f9, 0xa21caf), // Fuchsia
                (0xfb923c, 0xea580c), // Orange
                (0xa3e635, 0x4d7c0f), // Lime
                (0xfb7185, 0xe11d48), // Rose
            ];
            let hash = lower
                .bytes()
                .fold(5381usize, |acc, b| acc.wrapping_mul(33).wrapping_add(b as usize));
            PALETTE[hash % PALETTE.len()]
        }
    };
    color_pill(ui, bucket, dark_fg, light_fg);
}

pub fn version_pill(ui: &mut Ui<'_>, version: &str) {
    color_pill(ui, version, 0xa5b4fc, 0x4f46e5); // Soft Indigo
}

pub fn size_pill(ui: &mut Ui<'_>, label: &str, bytes: u64) {
    const MB: u64 = 1024 * 1024;
    if bytes >= 200 * MB {
        color_pill(ui, label, 0xfbbf24, 0xb45309); // Amber for large apps
    } else if bytes >= 50 * MB {
        color_pill(ui, label, 0x67e8f9, 0x0e7490); // Cyan for medium apps
    } else {
        color_pill(ui, label, 0x94a3b8, 0x475569); // Clean Slate for lightweight apps
    }
}
