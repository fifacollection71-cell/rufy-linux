use iced::widget::{
    button, checkbox, container, pick_list, progress_bar, radio, scrollable, text_input, toggler,
};
use iced::{Background, Border, Color, Shadow, Theme, Vector, window};

// Core palette extracted from v0.8.0 desktop mockups
const BG_WINDOW: Color = Color::from_rgb(0.043, 0.055, 0.078); // #0B0E14
const BG_HEADER: Color = Color::from_rgb(0.059, 0.075, 0.106); // #0F131B
const BG_CARD: Color = Color::from_rgb(0.075, 0.094, 0.129); // #131821
const BG_INNER: Color = Color::from_rgb(0.055, 0.071, 0.102); // #0E121A
const BG_DOCK: Color = Color::from_rgb(0.063, 0.078, 0.110); // #10141C

pub const BORDER_SUBTLE: Color = Color::from_rgb(0.133, 0.165, 0.224); // #222A39
const BORDER_ACTIVE: Color = Color::from_rgb(0.231, 0.510, 0.965); // #3B82F6

pub const TEXT_PRIMARY: Color = Color::from_rgb(0.945, 0.961, 0.980); // #F1F5F9
pub const TEXT_SECONDARY: Color = Color::from_rgb(0.678, 0.725, 0.800); // #ADB9CC
pub const TEXT_MUTED: Color = Color::from_rgb(0.478, 0.525, 0.608); // #7A869B

const ACCENT_BLUE: Color = Color::from_rgb(0.145, 0.388, 0.922); // #2563EB
const ACCENT_BLUE_HOVER: Color = Color::from_rgb(0.231, 0.510, 0.965); // #3B82F6
const BLUE_TINT_BG: Color = Color::from_rgb(0.078, 0.145, 0.255); // #142541
const BLUE_TINT_BORDER: Color = Color::from_rgb(0.145, 0.290, 0.518); // #254A84
pub const BLUE_TINT_TEXT: Color = Color::from_rgb(0.376, 0.647, 0.980); // #60A5FA

pub const GREEN_FILL: Color = Color::from_rgb(0.086, 0.639, 0.290); // #16A34A
pub const GREEN_TEXT: Color = Color::from_rgb(0.290, 0.871, 0.502); // #4ADE80
const GREEN_TINT_BG: Color = Color::from_rgb(0.059, 0.161, 0.118); // #0F291E
const GREEN_TINT_BORDER: Color = Color::from_rgb(0.118, 0.302, 0.220); // #1E4D38

pub const AMBER_TEXT: Color = Color::from_rgb(0.961, 0.620, 0.043); // #F59E0B
const AMBER_TINT_BG: Color = Color::from_rgb(0.157, 0.118, 0.059); // #281E0F
const AMBER_TINT_BORDER: Color = Color::from_rgb(0.353, 0.263, 0.098); // #5A4319

pub const RED_FILL: Color = Color::from_rgb(0.863, 0.149, 0.149); // #DC2626
const RED_HOVER: Color = Color::from_rgb(0.937, 0.267, 0.267); // #EF4444
const RED_HEADER: Color = Color::from_rgb(0.659, 0.110, 0.110); // #A81C1C
pub const RED_TEXT: Color = Color::from_rgb(0.973, 0.443, 0.443); // #F87171
const RED_BORDER: Color = Color::from_rgb(0.510, 0.125, 0.125); // #822020

pub fn app_theme() -> Theme {
    Theme::custom(
        "Rufy Linux Dark".to_string(),
        iced::theme::Palette {
            background: BG_WINDOW,
            text: TEXT_PRIMARY,
            primary: ACCENT_BLUE,
            success: GREEN_FILL,
            danger: RED_FILL,
        },
    )
}

fn bordered_box(bg: Color, border_color: Color, width: f32, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border_color,
            width,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

pub fn header_bar_style(_theme: &Theme) -> container::Style {
    bordered_box(BG_HEADER, BORDER_SUBTLE, 1.0, 0.0)
}

pub fn card_style(_theme: &Theme) -> container::Style {
    bordered_box(BG_CARD, BORDER_SUBTLE, 1.0, 10.0)
}

pub fn card_drop_active_style(_theme: &Theme) -> container::Style {
    bordered_box(BLUE_TINT_BG, BORDER_ACTIVE, 1.5, 10.0)
}

pub fn card_danger_style(_theme: &Theme) -> container::Style {
    bordered_box(BG_CARD, RED_BORDER, 1.5, 10.0)
}

pub fn card_success_style(_theme: &Theme) -> container::Style {
    bordered_box(BG_CARD, GREEN_TINT_BORDER, 1.5, 10.0)
}

pub fn inner_box_style(_theme: &Theme) -> container::Style {
    bordered_box(BG_INNER, BORDER_SUBTLE, 1.0, 8.0)
}

pub fn dock_style(_theme: &Theme) -> container::Style {
    bordered_box(BG_DOCK, BORDER_SUBTLE, 1.0, 10.0)
}

pub fn pill_neutral_style(_theme: &Theme) -> container::Style {
    bordered_box(Color::from_rgb(0.118, 0.145, 0.196), BORDER_SUBTLE, 1.0, 6.0)
}

pub fn pill_green_style(_theme: &Theme) -> container::Style {
    bordered_box(GREEN_TINT_BG, GREEN_TINT_BORDER, 1.0, 6.0)
}

pub fn pill_amber_style(_theme: &Theme) -> container::Style {
    bordered_box(AMBER_TINT_BG, AMBER_TINT_BORDER, 1.0, 6.0)
}

pub fn pill_blue_style(_theme: &Theme) -> container::Style {
    bordered_box(BLUE_TINT_BG, BLUE_TINT_BORDER, 1.0, 6.0)
}

pub fn pill_red_style(_theme: &Theme) -> container::Style {
    bordered_box(Color::from_rgb(0.220, 0.067, 0.067), RED_BORDER, 1.0, 6.0)
}

pub fn icon_badge_style(_theme: &Theme) -> container::Style {
    bordered_box(ACCENT_BLUE, ACCENT_BLUE_HOVER, 1.0, 6.0)
}

pub fn modal_backdrop_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.02, 0.03, 0.05, 0.78))),
        ..Default::default()
    }
}

pub fn modal_card_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CARD)),
        border: Border {
            color: RED_BORDER,
            width: 1.5,
            radius: 12.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.65),
            offset: Vector::new(0.0, 12.0),
            blur_radius: 32.0,
        },
        ..Default::default()
    }
}

pub fn modal_header_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(RED_HEADER)),
        border: Border {
            color: RED_BORDER,
            width: 0.0,
            radius: iced::border::Radius {
                top_left: 10.0,
                top_right: 10.0,
                bottom_right: 0.0,
                bottom_left: 0.0,
            },
        },
        ..Default::default()
    }
}

pub fn radio_card_style(selected: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| {
        bordered_box(
            if selected {
                Color::from_rgb(0.067, 0.102, 0.165)
            } else {
                BG_INNER
            },
            if selected { BORDER_ACTIVE } else { BORDER_SUBTLE },
            if selected { 1.5 } else { 1.0 },
            8.0,
        )
    }
}

pub fn primary_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, text_color) = match status {
        button::Status::Hovered => (ACCENT_BLUE_HOVER, TEXT_PRIMARY),
        button::Status::Pressed => (Color::from_rgb(0.114, 0.306, 0.745), TEXT_PRIMARY),
        button::Status::Disabled => (Color::from_rgb(0.125, 0.165, 0.235), TEXT_MUTED),
        button::Status::Active => (ACCENT_BLUE, TEXT_PRIMARY),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

pub fn danger_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, text_color) = match status {
        button::Status::Hovered => (RED_HOVER, TEXT_PRIMARY),
        button::Status::Pressed => (Color::from_rgb(0.725, 0.110, 0.110), TEXT_PRIMARY),
        button::Status::Disabled => (Color::from_rgb(0.240, 0.110, 0.110), TEXT_MUTED),
        button::Status::Active => (RED_FILL, TEXT_PRIMARY),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 8.0.into(),
        },
        ..Default::default()
    }
}

pub fn secondary_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border_color, text_color) = match status {
        button::Status::Hovered => (
            Color::from_rgb(0.141, 0.176, 0.239),
            Color::from_rgb(0.235, 0.290, 0.388),
            TEXT_PRIMARY,
        ),
        button::Status::Pressed => (
            Color::from_rgb(0.094, 0.118, 0.165),
            BORDER_SUBTLE,
            TEXT_PRIMARY,
        ),
        button::Status::Disabled => (BG_INNER, BORDER_SUBTLE, TEXT_MUTED),
        button::Status::Active => (
            Color::from_rgb(0.106, 0.133, 0.184),
            BORDER_SUBTLE,
            TEXT_PRIMARY,
        ),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

pub fn tab_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        if active {
            button::Style {
                background: Some(Background::Color(ACCENT_BLUE)),
                text_color: TEXT_PRIMARY,
                border: Border {
                    color: ACCENT_BLUE_HOVER,
                    width: 1.0,
                    radius: 7.0.into(),
                },
                ..Default::default()
            }
        } else {
            let bg = match status {
                button::Status::Hovered => Color::from_rgb(0.118, 0.145, 0.196),
                _ => BG_INNER,
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: TEXT_SECONDARY,
                border: Border {
                    color: BORDER_SUBTLE,
                    width: 1.0,
                    radius: 7.0.into(),
                },
                ..Default::default()
            }
        }
    }
}

pub fn link_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let text_color = match status {
        button::Status::Hovered => TEXT_PRIMARY,
        button::Status::Disabled => TEXT_MUTED,
        _ => BLUE_TINT_TEXT,
    };
    button::Style {
        background: None,
        text_color,
        ..Default::default()
    }
}

pub fn input_style(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut s = text_input::default(theme, status);
    s.background = Background::Color(BG_INNER);
    s.border = Border {
        color: match status {
            text_input::Status::Focused => BORDER_ACTIVE,
            text_input::Status::Hovered => Color::from_rgb(0.220, 0.271, 0.365),
            _ => BORDER_SUBTLE,
        },
        width: 1.0,
        radius: 7.0.into(),
    };
    s.value = TEXT_PRIMARY;
    s.placeholder = TEXT_MUTED;
    s.selection = BLUE_TINT_BG;
    s
}

pub fn pick_list_style(theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let mut s = pick_list::default(theme, status);
    s.background = Background::Color(BG_INNER);
    s.text_color = TEXT_PRIMARY;
    s.placeholder_color = TEXT_MUTED;
    s.handle_color = TEXT_SECONDARY;
    s.border = Border {
        color: match status {
            pick_list::Status::Hovered | pick_list::Status::Opened => BORDER_ACTIVE,
            pick_list::Status::Active => BORDER_SUBTLE,
        },
        width: 1.0,
        radius: 7.0.into(),
    };
    s
}

pub fn progress_bar_style(danger: bool) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_theme| progress_bar::Style {
        background: Background::Color(Color::from_rgb(0.118, 0.145, 0.196)),
        bar: Background::Color(if danger { RED_FILL } else { ACCENT_BLUE_HOVER }),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 4.0.into(),
        },
    }
}

pub fn checkbox_style(theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    let mut s = checkbox::primary(theme, status);
    s.border.radius = 4.0.into();
    s.text_color = Some(TEXT_PRIMARY);
    s
}

pub fn toggler_style(theme: &Theme, status: toggler::Status) -> toggler::Style {
    let mut s = toggler::default(theme, status);
    match status {
        toggler::Status::Active { is_toggled: true }
        | toggler::Status::Hovered { is_toggled: true } => {
            s.background = ACCENT_BLUE_HOVER;
            s.foreground = TEXT_PRIMARY;
        }
        _ => {
            s.background = Color::from_rgb(0.176, 0.212, 0.278);
            s.foreground = TEXT_SECONDARY;
        }
    }
    s
}

pub fn radio_style(theme: &Theme, status: radio::Status) -> radio::Style {
    let mut s = radio::default(theme, status);
    s.border_color = BORDER_ACTIVE;
    s.dot_color = ACCENT_BLUE_HOVER;
    s.text_color = Some(TEXT_PRIMARY);
    s
}

pub fn scrollable_style(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut s = scrollable::default(theme, status);
    s.container = inner_box_style(theme);
    s
}

pub fn solid_fill_style(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(color)),
        ..Default::default()
    }
}

pub fn bar_frame_style(_theme: &Theme) -> container::Style {
    container::Style {
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

/// Builds an embedded 64x64 RGBA window icon matching the rufy-linux dark/blue theme.
pub fn build_window_icon() -> Option<window::Icon> {
    const SIZE: u32 = 64;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let in_rounded_rect = |x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32| -> bool {
        if x < x0 || x > x1 || y < y0 || y > y1 {
            return false;
        }
        let cx = x.clamp(x0 + r, x1 - r);
        let cy = y.clamp(y0 + r, y1 - r);
        let dx = x - cx;
        let dy = y - cy;
        dx * dx + dy * dy <= r * r
    };

    for y in 0..SIZE {
        for x in 0..SIZE {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            if !in_rounded_rect(fx, fy, 2.0, 2.0, 62.0, 62.0, 14.0) {
                continue;
            }

            // Outer 2px border (#3B82F6), inner vertical gradient (#2563EB -> #12265C)
            let inside_border = in_rounded_rect(fx, fy, 4.0, 4.0, 60.0, 60.0, 12.0);
            let mut px = if inside_border {
                let t = (fy - 4.0) / 56.0;
                [
                    (37.0 * (1.0 - t) + 18.0 * t) as u8,
                    (99.0 * (1.0 - t) + 38.0 * t) as u8,
                    (235.0 * (1.0 - t) + 92.0 * t) as u8,
                    255,
                ]
            } else {
                [59, 130, 246, 255]
            };

            // USB metal plug (top) with two pin cutouts
            if in_rounded_rect(fx, fy, 23.0, 11.0, 41.0, 25.0, 2.0) {
                let is_pin = ((26.0..=30.0).contains(&fx) || (34.0..=38.0).contains(&fx))
                    && (15.0..=20.0).contains(&fy);
                px = if is_pin { [30, 41, 59, 255] } else { [226, 232, 240, 255] };
            }

            // USB flash drive body + dark recessed strip + green LED bar (#4ADE80)
            if in_rounded_rect(fx, fy, 17.0, 24.0, 47.0, 53.0, 6.0) {
                px = [241, 245, 249, 255];
                if in_rounded_rect(fx, fy, 22.0, 32.0, 42.0, 45.0, 3.0) {
                    px = if in_rounded_rect(fx, fy, 25.0, 36.5, 39.0, 40.5, 1.5) {
                        [74, 222, 128, 255]
                    } else {
                        [15, 23, 42, 255]
                    };
                }
            }

            let idx = ((y * SIZE + x) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&px);
        }
    }

    window::icon::from_rgba(rgba, SIZE, SIZE).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_icon_builds_cleanly() {
        assert!(build_window_icon().is_some());
    }
}
