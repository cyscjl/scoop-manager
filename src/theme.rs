use cpui::{BaseColor, Color, Style, Theme, Ui};

pub fn winc_dark_theme() -> Theme {
    let base = Theme::dark()
        .with_base_color(BaseColor::Slate)
        .with_accent(Color::hex(0x4c8bf5))
        .with_radius(8.0);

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
        ..base
    }
}

pub fn winc_light_theme() -> Theme {
    Theme::light()
        .with_base_color(BaseColor::Slate)
        .with_accent(Color::hex(0x3b82f6))
        .with_radius(8.0)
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
