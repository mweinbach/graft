//! Rune / OpenCode design tokens (rune_theme_opencode::kit + rune_theme_opencode::theme)
//! poured into GitHub Desktop 3.6.3's exact layout metrics, plus the shared flat primitives
//! (buttons, checkbox, fields, badges, hairlines) every pane builds from.

use crate::git::{CheckStatus, FileStatusKind};
use rune::{
    Color, Cursor, Curve, Easing, El, Icon, Spring, TextEdit, TextStyle, Tx, col, el, icon, row,
    text, text_input,
};
use rune_kit::Kit;
use rune_kit::syntax::{Syntax, SyntaxTheme};

use crate::icons;

/// Exact GitHub Desktop layout metrics (app/styles/_variables.scss).
/// Exact GitHub Desktop 28px macOS/Windows titlebar strip above the 50px toolbar.
/// On Linux we use the native OS frame (0px custom strip), matching GitHub Desktop.
pub const TITLEBAR_HEIGHT: f32 = 28.0;
pub const TOOLBAR_HEIGHT: f32 = 50.0;

/// The browser build keeps the strip too, so the page shows the window as macOS draws it (and as
/// its still, rendered on macOS, does), without the window's controls.
#[inline]
pub const fn titlebar_strip_height() -> f32 {
    if cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_arch = "wasm32"
    )) {
        TITLEBAR_HEIGHT
    } else {
        0.0
    }
}

/// Whether shortcuts read as macOS writes them (⌘, ⇧): on a Mac, and in a browser on an Apple
/// device.
pub fn mac_keys() -> bool {
    #[cfg(target_arch = "wasm32")]
    return crate::web::apple();
    #[cfg(not(target_arch = "wasm32"))]
    cfg!(target_os = "macos")
}

/// The platform's native file manager label for "Reveal in ..." / "Show in ..." actions.
pub fn os_file_manager_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else if cfg!(target_os = "windows") {
        "Explorer"
    } else {
        "File Manager"
    }
}

/// Named OpenCode colour scales used for commit graph lanes in the History rail.
pub const GRAPH_COLORS: [&str; 6] = ["cobalt", "mint", "lilac", "coral", "amber", "blue"];

/// Step-9 lane colour for a History commit graph rail index.
#[inline]
pub fn graph_lane_color(dark: bool, idx: usize) -> Color {
    rune_theme_opencode::scale(GRAPH_COLORS[idx % GRAPH_COLORS.len()], dark, 9)
}

#[inline]
pub const fn top_chrome_height() -> f32 {
    titlebar_strip_height() + TOOLBAR_HEIGHT
}
pub const TAB_BAR_HEIGHT: f32 = 29.0;
pub const FILE_ROW_HEIGHT: f32 = 29.0;
pub const COMMIT_ROW_HEIGHT: f32 = 58.0;
pub const DIFF_LINE_HEIGHT: f32 = 20.0;
pub const SIDEBAR_MIN_W: f32 = 200.0;
pub const SIDEBAR_MAX_W: f32 = 520.0;
pub const COMMIT_FILES_MIN_W: f32 = 180.0;
pub const COMMIT_FILES_MAX_W: f32 = 460.0;
/// GitHub Desktop's --spacing (10px) and --spacing-half.
pub const SPACING: f32 = 10.0;
pub const SPACING_HALF: f32 = 5.0;
/// GitHub Desktop's 25px --button-height / text field height plus Rune's 1px hairline.
pub const CONTROL_HEIGHT: f32 = 26.0;
/// Rune radius scale (md 6, sm 4); md is also GitHub Desktop's --border-radius.
pub const RADIUS: f32 = 6.0;
pub const RADIUS_SM: f32 = 4.0;

/// Snappy critically-damped Rune springs (bounce = 0) tuned for crisp desktop click response.
pub const SPRING_POPOVER: Spring = Spring::new(0.10, 0.0);
pub const SPRING_TAB: Spring = Spring::new(0.14, 0.0);
pub const SPRING_PANEL: Spring = Spring::new(0.16, 0.0);
pub const SPRING_UNDO: Spring = Spring::new(0.18, 0.0);
/// Wrap a transition so its opacity finishes within the first 25% of the spring (no ghostly fade).
pub fn crisp_transition(t: rune::Transition) -> rune::Transition {
    let mut out = rune::Transition::asymmetric(t, t);
    out.insertion.opacity_window = (0.0, 0.25);
    out.removal.opacity_window = (0.0, 0.30);
    out
}
pub const HOVER_IN: Curve = Curve::tween(0.0, Easing::LINEAR);
pub const HOVER_OUT: Curve = Curve::tween(0.06, Easing::EASE_OUT);

/// GitHub Desktop's 12px UI scale set in Rune's Inter (balanced variable weights).
pub const FONT_UI: TextStyle = TextStyle::new(12.0, 400.0).lh(16.0);
pub const FONT_UI_MEDIUM: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
pub const FONT_UI_SEMIBOLD: TextStyle = TextStyle::new(12.0, 580.0).lh(16.0);
pub const FONT_UI_NUM: TextStyle = TextStyle::new(12.0, 450.0).lh(16.0).features("'tnum' 1");
pub const FONT_SM: TextStyle = TextStyle::new(11.0, 400.0).lh(15.0).tracking(0.02);
pub const FONT_SM_MEDIUM: TextStyle = TextStyle::new(11.0, 500.0).lh(15.0).tracking(0.02);
pub const FONT_SM_SEMIBOLD: TextStyle = TextStyle::new(11.0, 580.0).lh(15.0).tracking(0.02);
pub const FONT_SM_NUM: TextStyle = TextStyle::new(11.0, 480.0)
    .lh(15.0)
    .tracking(0.02)
    .features("'tnum' 1");
pub const FONT_XS: TextStyle = TextStyle::new(10.0, 580.0)
    .lh(13.0)
    .tracking(0.08)
    .features("'tnum' 1");
pub const FONT_MD: TextStyle = TextStyle::new(14.0, 580.0).lh(19.0).tracking(-0.05);
pub const FONT_LG: TextStyle = TextStyle::new(18.0, 560.0).lh(24.0).tracking(-0.2);
pub const FONT_XL: TextStyle = TextStyle::new(28.0, 380.0).lh(34.0).tracking(-0.5);
/// IBM Plex Mono at 12px: every glyph advances 0.6 em (MONO_ADVANCE).
pub const FONT_DIFF: TextStyle = TextStyle::new(12.0, 400.0).mono().lh(20.0);
pub const FONT_DIFF_NUM: TextStyle = TextStyle::new(11.0, 400.0)
    .mono()
    .lh(20.0)
    .features("'tnum' 1");
pub const FONT_MONO_SM: TextStyle = TextStyle::new(11.0, 400.0).mono().lh(15.0);
/// Advance of one FONT_DIFF glyph (IBM Plex Mono is 600 units per 1000 em).
pub const MONO_ADVANCE: f32 = 12.0 * 0.6;

/// top composited over the opaque base: Rune's translucent overlay tokens resolved to a solid
/// colour, for fills other content scrolls underneath (sticky gutters, hover rows).
#[inline]
pub fn over(top: Color, base: Color) -> Color {
    base.mix(top.alpha(1.0), top.a).alpha(1.0)
}

/// The Rune kit for an appearance (palette, elevation shadows, radii, motion).
#[inline]
pub fn kit(dark: bool) -> &'static Kit {
    rune_theme_opencode::kit(dark)
}

/// One colour token of the OpenCode theme by name (syntax-keyword, surface-diff-add-base, ...).
#[inline]
fn token(dark: bool, name: &str) -> Color {
    rune_theme_opencode::theme(dark).color(name)
}

/// Every colour the app paints, resolved from Rune's OpenCode tokens and laid out along
/// GitHub Desktop's surface hierarchy (toolbar, sidebar, panes, headers, diff gutter).
#[derive(Clone, Copy, Debug)]
pub struct GitTheme {
    pub dark: bool,

    // Core surfaces
    pub bg: Color,
    pub box_bg: Color,
    pub box_alt_bg: Color,
    pub box_hover_bg: Color,
    pub box_selected_bg: Color,
    pub box_selected_active_bg: Color,
    pub raised_bg: Color,
    pub hover_overlay: Color,
    pub border: Color,
    pub border_muted: Color,
    pub border_contrast: Color,
    pub focus: Color,
    pub overlay_scrim: Color,
    pub foldout_scrim: Color,

    // Text
    pub text: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub text_on_accent: Color,
    pub link: Color,

    // Toolbar (Rune's deep chrome in dark, a crisp hairlined layer in light)
    pub toolbar_bg: Color,
    pub toolbar_border: Color,
    pub toolbar_hover_bg: Color,
    pub toolbar_active_bg: Color,
    pub toolbar_active_text: Color,
    pub toolbar_text: Color,
    pub toolbar_secondary: Color,
    pub toolbar_badge_bg: Color,

    // Tabs
    pub tab_bg: Color,
    pub tab_hover_bg: Color,
    pub tab_active_bar: Color,
    pub tab_count_bg: Color,

    // Accent, buttons & state colours
    pub accent: Color,
    pub accent_hover: Color,
    pub secondary_btn_bg: Color,
    pub secondary_btn_hover_bg: Color,
    pub danger: Color,
    pub danger_bg: Color,
    pub danger_border: Color,
    pub warning: Color,
    pub warning_bg: Color,
    pub warning_border: Color,
    pub success: Color,
    pub success_bg: Color,
    pub success_border: Color,

    // Git file status colours
    pub status_new: Color,
    pub status_modified: Color,
    pub status_deleted: Color,
    pub status_renamed: Color,
    pub status_conflicted: Color,

    // Diff (OpenCode surface-diff-* / text-diff-*)
    pub diff_bg: Color,
    pub diff_gutter_bg: Color,
    pub diff_border: Color,
    pub diff_line_num: Color,
    pub diff_add_bg: Color,
    pub diff_add_gutter_bg: Color,
    pub diff_add_word_bg: Color,
    pub diff_add_text: Color,
    pub diff_del_bg: Color,
    pub diff_del_gutter_bg: Color,
    pub diff_del_word_bg: Color,
    pub diff_del_text: Color,
    pub diff_hunk_bg: Color,
    pub diff_hunk_gutter_bg: Color,
    pub diff_hunk_text: Color,
    pub diff_selected_bar: Color,
    pub diff_unselected_bar: Color,
    pub diff_empty_bg: Color,

    // Syntax (OpenCode syntax-*)
    pub syn_keyword: Color,
    pub syn_string: Color,
    pub syn_comment: Color,
    pub syn_type: Color,
    pub syn_function: Color,
    pub syn_property: Color,
    pub syn_number: Color,
    pub syn_variable: Color,
    pub syn_punctuation: Color,
    pub syn_operator: Color,
    pub syn_regex: Color,

    // Badges & chips
    pub badge_bg: Color,
    pub badge_text: Color,
    pub co_author_bg: Color,
    pub co_author_border: Color,
    pub suggested_bg: Color,
}

impl GitTheme {
    pub fn for_mode(dark: bool) -> Self {
        static THEMES: [[std::sync::OnceLock<GitTheme>; 2]; 2] =
            [const { [const { std::sync::OnceLock::new() }; 2] }; 2];
        let srgb = rune::theme::blends_srgb();
        *THEMES[dark as usize][srgb as usize]
            .get_or_init(|| rune::theme::with_blend(srgb, || Self::from_rune(dark)))
    }

    /// Both appearances come from the same Rune tokens; only which layer plays which
    /// GitHub Desktop role differs (dark sinks the chrome, light lifts the content to white).
    fn from_rune(dark: bool) -> Self {
        let k = kit(dark);
        let c = &k.c;
        let tk = |name: &str| token(dark, name);

        let bg = if dark {
            c.bg_base
        } else {
            Color::srgb(0xffffff)
        };
        let box_bg = if dark { c.page } else { Color::srgb(0xffffff) };
        let box_alt_bg = if dark {
            c.surface_base
        } else {
            Color::srgb(0xf6f8fa)
        };
        let accent = if dark {
            c.bg_accent
        } else {
            Color::srgb(0x0969da)
        };
        let border = if dark {
            c.border_base
        } else {
            Color::srgb(0xd0d7de)
        };
        let border_muted = if dark {
            c.border_muted
        } else {
            Color::srgb(0xe1e4e8)
        };
        let border_contrast = if dark {
            c.border_strong
        } else {
            Color::srgb(0x8c959f)
        };
        let raised_bg = if dark {
            c.layer_01
        } else {
            Color::srgb(0xffffff)
        };
        let secondary_btn_bg = if dark {
            over(c.bg_button_neutral, raised_bg)
        } else {
            Color::srgb(0xf6f8fa)
        };
        let secondary_btn_hover_bg = if dark {
            over(c.hover, secondary_btn_bg)
        } else {
            Color::srgb(0xf0f2f5)
        };
        // Both light and dark use GitHub Desktop's signature anchored dark charcoal top bar;
        // opening a foldout lifts its active segment to the pane's own surface (`bg`).
        let (
            toolbar_bg,
            toolbar_border,
            toolbar_hover_bg,
            toolbar_text,
            toolbar_secondary,
            toolbar_badge_bg,
        ) = if dark {
            (
                c.bg_deep,
                border,
                over(c.hover, c.bg_deep),
                c.text_base,
                c.text_muted,
                c.layer_02,
            )
        } else {
            (
                Color::srgb(0x24292f),
                Color::srgb(0x161b22),
                Color::srgb(0x32383f),
                Color::srgb(0xffffff),
                Color::srgb(0x9ca3af),
                Color::srgb(0x3b434b),
            )
        };

        // Diff tints: OpenCode's surface-diff-* steps; word highlights mix a further step of the
        // text-diff-* ink in, so changed tokens read without any glow.
        let add_text = if dark {
            tk("text-diff-add-base")
        } else {
            Color::srgb(0x116329)
        };
        let del_text = tk("text-diff-delete-base");
        let (add_bg, add_gutter, del_bg, del_gutter) = if dark {
            (
                tk("surface-diff-add-weak").mix(bg, 0.3),
                tk("surface-diff-add-strong").mix(tk("surface-diff-add-weak"), 0.35),
                tk("surface-diff-delete-weak").mix(bg, 0.3),
                tk("surface-diff-delete-strong").mix(tk("surface-diff-delete-weak"), 0.35),
            )
        } else {
            (
                tk("surface-diff-add-weak").mix(tk("surface-diff-add-base"), 0.55),
                tk("surface-diff-add-base"),
                tk("surface-diff-delete-weak").mix(tk("surface-diff-delete-base"), 0.7),
                tk("surface-diff-delete-base").mix(tk("surface-diff-delete-strong"), 0.35),
            )
        };
        let (add_word, del_word) = if dark {
            (
                add_gutter.mix(add_text, 0.24),
                del_gutter.mix(del_text, 0.24),
            )
        } else {
            (
                tk("surface-diff-add-strong"),
                tk("surface-diff-delete-strong"),
            )
        };
        let (hunk_bg, hunk_gutter) = if dark {
            (
                tk("surface-diff-hidden-weak"),
                tk("surface-diff-hidden-base"),
            )
        } else {
            (
                tk("surface-diff-hidden-weak").mix(bg, 0.45),
                tk("surface-diff-hidden-weak"),
            )
        };
        // Context lines share the code's own surface (OpenCode's flat diff); only changed and
        // hunk rows tint their gutter, and a 1px hairline closes it off.
        let gutter = bg;
        let quiet_fill = if dark {
            c.layer_02
        } else {
            Color::srgb(0xeaeef2)
        };
        let text = if dark {
            c.text_base
        } else {
            Color::srgb(0x1f2328)
        };
        let text_secondary = if dark {
            c.text_muted
        } else {
            Color::srgb(0x57606a)
        };
        let text_muted = if dark {
            Color::srgb(0x9e9e9e)
        } else {
            Color::srgb(0x57606a)
        };
        let warning = if dark {
            c.warning.fg
        } else {
            Color::srgb(0x7d5300)
        };
        let success = if dark {
            c.success.fg
        } else {
            Color::srgb(0x116329)
        };

        Self {
            dark,
            bg,
            box_bg,
            box_alt_bg,
            box_hover_bg: if dark {
                over(c.hover, box_bg)
            } else {
                Color::srgb(0xf6f8fa)
            },
            box_selected_bg: quiet_fill,
            box_selected_active_bg: accent,
            raised_bg,
            hover_overlay: if dark {
                c.hover
            } else {
                Color::BLACK.alpha(0.05)
            },
            border,
            border_muted,
            border_contrast,
            focus: if dark {
                c.border_focus
            } else {
                Color::srgb(0x0969da)
            },
            overlay_scrim: c.scrim,
            foldout_scrim: Color::BLACK.alpha(if dark { 0.32 } else { 0.16 }),

            text,
            text_secondary,
            text_muted,
            text_on_accent: Color::WHITE,
            link: if dark {
                c.text_accent
            } else {
                Color::srgb(0x0550ae)
            },

            toolbar_bg,
            toolbar_border,
            toolbar_hover_bg,
            toolbar_active_bg: bg,
            toolbar_active_text: text,
            toolbar_text,
            toolbar_secondary,
            toolbar_badge_bg,

            tab_bg: box_bg,
            tab_hover_bg: if dark {
                over(c.hover, box_bg)
            } else {
                Color::srgb(0xf6f8fa)
            },
            tab_active_bar: accent,
            tab_count_bg: quiet_fill,

            accent,
            accent_hover: if dark {
                accent.mix(c.black, 0.15)
            } else {
                Color::srgb(0x0860ca)
            },
            secondary_btn_bg,
            secondary_btn_hover_bg,
            danger: c.danger.fg,
            danger_bg: c.danger.bg,
            danger_border: c.danger.border,
            warning,
            warning_bg: c.warning.bg,
            warning_border: c.warning.border,
            success,
            success_bg: c.success.bg,
            success_border: c.success.border,

            status_new: success,
            status_modified: warning,
            status_deleted: c.danger.fg,
            status_renamed: c.info.fg,
            status_conflicted: if dark {
                rune_theme_opencode::brand(dark)
            } else {
                Color::srgb(0xcf222e)
            },

            diff_bg: bg,
            diff_gutter_bg: gutter,
            diff_border: border,
            diff_line_num: if dark {
                c.text_faint
            } else {
                Color::srgb(0x57606a)
            },
            diff_add_bg: add_bg,
            diff_add_gutter_bg: add_gutter,
            diff_add_word_bg: add_word,
            diff_add_text: add_text,
            diff_del_bg: del_bg,
            diff_del_gutter_bg: del_gutter,
            diff_del_word_bg: del_word,
            diff_del_text: del_text,
            diff_hunk_bg: hunk_bg,
            diff_hunk_gutter_bg: hunk_gutter,
            diff_hunk_text: c.text_muted,
            diff_selected_bar: accent,
            diff_unselected_bar: if dark { c.layer_03 } else { c.layer_04 },
            diff_empty_bg: tk("surface-diff-skip-base").mix(bg, if dark { 0.0 } else { 0.4 }),

            syn_keyword: tk("syntax-keyword"),
            syn_string: tk("syntax-string"),
            syn_comment: tk("syntax-comment"),
            syn_type: tk("syntax-type"),
            syn_function: tk("syntax-property"),
            syn_property: tk("syntax-info"),
            syn_number: tk("syntax-constant"),
            syn_variable: tk("syntax-variable"),
            syn_punctuation: tk("syntax-punctuation"),
            syn_operator: tk("syntax-operator"),
            syn_regex: tk("syntax-regexp"),

            badge_bg: quiet_fill,
            badge_text: c.text_base,
            co_author_bg: c.info.bg,
            co_author_border: c.info.border,
            suggested_bg: c.info.bg.mix(bg, if dark { 0.55 } else { 0.35 }),
        }
    }

    /// The Rune syntax theme with every kind coloured by OpenCode's own syntax-* tokens.
    pub fn syntax(&self) -> SyntaxTheme {
        SyntaxTheme::from_kit(kit(self.dark))
            .with(Syntax::Keyword, self.syn_keyword)
            .with(Syntax::String, self.syn_string)
            .with(Syntax::Number, self.syn_number)
            .with(Syntax::Comment, self.syn_comment)
            .with(Syntax::Type, self.syn_type)
            .with(Syntax::Function, self.syn_function)
            .with(Syntax::Property, self.syn_property)
            .with(Syntax::Punctuation, self.syn_punctuation)
            .with(Syntax::Operator, self.syn_operator)
            .with(Syntax::Variable, self.syn_variable)
            .with(Syntax::Parameter, self.syn_variable)
            .with(Syntax::Regex, self.syn_regex)
            .with(Syntax::Attribute, self.syn_function)
            .with(Syntax::Heading, self.syn_keyword)
            .with(Syntax::Link, self.syn_number)
            .with(Syntax::Inserted, self.diff_add_text)
            .with(Syntax::Deleted, self.diff_del_text)
    }

    pub fn status_color(&self, status: FileStatusKind) -> Color {
        match status {
            FileStatusKind::New | FileStatusKind::Untracked => self.status_new,
            FileStatusKind::Modified => self.status_modified,
            FileStatusKind::Deleted => self.status_deleted,
            FileStatusKind::Renamed | FileStatusKind::Copied => self.status_renamed,
            FileStatusKind::Conflicted => self.status_conflicted,
        }
    }

    pub fn status_icon(&self, status: FileStatusKind) -> &'static Icon {
        match status {
            FileStatusKind::New | FileStatusKind::Untracked => &icons::DIFF_ADDED,
            FileStatusKind::Modified => &icons::DIFF_MODIFIED,
            FileStatusKind::Deleted => &icons::DIFF_REMOVED,
            FileStatusKind::Renamed | FileStatusKind::Copied => &icons::DIFF_RENAMED,
            FileStatusKind::Conflicted => &icons::ALERT,
        }
    }

    pub fn check_color(&self, status: CheckStatus) -> Color {
        match status {
            CheckStatus::Success => self.success,
            CheckStatus::Failure => self.danger,
            CheckStatus::Pending => self.warning,
            CheckStatus::Neutral | CheckStatus::Skipped | CheckStatus::Cancelled => {
                self.text_secondary
            }
        }
    }

    pub fn check_icon(&self, status: CheckStatus) -> &'static Icon {
        match status {
            CheckStatus::Success => &icons::CHECK,
            CheckStatus::Failure => &icons::X,
            CheckStatus::Pending => &icons::DOT_FILL,
            CheckStatus::Neutral | CheckStatus::Skipped | CheckStatus::Cancelled => &icons::CLOCK,
        }
    }
}

/// Rune's floating elevation (0.5px ring + soft drops) for foldouts, menus and popovers.
pub fn floating(t: &GitTheme, e: El) -> El {
    let k = kit(t.dark);
    k.elevate(e, &k.elevation.floating)
}

/// Rune's overlay elevation for modal dialogs.
pub fn overlay(t: &GitTheme, e: El) -> El {
    let k = kit(t.dark);
    k.elevate(e, &k.elevation.overlay)
}

fn button_shell(key: impl Into<String>) -> El {
    let key: String = key.into();
    row()
        .key(key)
        .role("button")
        .h(CONTROL_HEIGHT)
        .px(12.0)
        .center()
        .gap(6.0)
        .radius(RADIUS)
        .hover_motion(HOVER_IN, HOVER_OUT)
}

/// Primary button: Rune accent fill, white semibold label, GitHub Desktop's control height.
pub fn primary_button<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let label: String = label.into();
    let mut b = button_shell(key).fill(t.accent).child(
        text(label)
            .font(FONT_UI_SEMIBOLD)
            .color(t.text_on_accent)
            .truncate(),
    );
    if enabled {
        b = b
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent_hover)
            .press_fill(t.accent_hover.mix(Color::BLACK, 0.10))
            .press_scale(0.98)
            .on_press(on_press);
    } else {
        b = b.opacity(0.5).disabled(true);
    }
    b
}

/// Secondary button: Rune's neutral button (soft fill with the kit's 0.5px ring and drop).
pub fn secondary_button<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let label: String = label.into();
    let k = kit(t.dark);
    let shell = button_shell(key)
        .px(12.0)
        .fill(t.secondary_btn_bg)
        .child(text(label).font(FONT_UI_MEDIUM).color(t.text).truncate());
    let mut b = if t.dark {
        k.elevate(shell, &k.elevation.button_neutral)
    } else {
        shell.border(1.0, t.border).box_shadow(rune::Shadow {
            y: 1.0,
            blur: 0.0,
            spread: 0.0,
            color: Color::BLACK.alpha(0.04),
            ..Default::default()
        })
    };
    if enabled {
        b = b
            .cursor(Cursor::Pointer)
            .hover_fill(t.secondary_btn_hover_bg)
            .press_fill(t.secondary_btn_hover_bg.mix(t.text, 0.08))
            .press_scale(0.98)
            .on_press(on_press);
    } else {
        b = b.opacity(0.5).disabled(true);
    }
    b
}

/// Destructive button: Rune's quiet danger state (tinted fill, danger ink and hairline).
pub fn danger_button<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let label: String = label.into();
    let mut b = button_shell(key)
        .fill(t.danger_bg)
        .border(1.0, t.danger_border)
        .child(
            text(label)
                .font(FONT_UI_SEMIBOLD)
                .color(t.danger)
                .truncate(),
        );
    if enabled {
        let hover_fill = if t.dark {
            t.danger_bg.mix(t.bg, 0.25)
        } else {
            t.danger_bg.mix(t.danger, 0.05)
        };
        b = b
            .cursor(Cursor::Pointer)
            .hover_fill(hover_fill)
            .press_scale(0.98)
            .on_press(on_press);
    } else {
        b = b.opacity(0.5).disabled(true);
    }
    b
}

/// Square icon-only button with a quiet hover pill.
pub fn icon_button<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    glyph: &'static Icon,
    size: f32,
    active: bool,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let key: String = key.into();
    row()
        .key(key)
        .role("button")
        .size(size, size)
        .center()
        .radius(RADIUS_SM)
        .cursor(Cursor::Pointer)
        .fill(if active {
            t.box_selected_bg
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if active {
            t.box_selected_bg
        } else {
            t.hover_overlay
        })
        .press_fill(t.hover_overlay.mix(t.text, 0.08))
        .hover_motion(HOVER_IN, HOVER_OUT)
        .press_scale(0.96)
        .on_press(on_press)
        .child(icon(glyph, 16.0).color(if active { t.text } else { t.text_secondary }))
}

/// Tri-state checkbox: 14px, Rune sm radius, accent fill when checked or mixed.
pub fn checkbox<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    checked: bool,
    indeterminate: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let key: String = key.into();
    let active = checked || indeterminate;
    let mut visual = el()
        .size(14.0, 14.0)
        .radius(RADIUS_SM)
        .center()
        .fill(if active { t.accent } else { t.raised_bg })
        .border(1.0, if active { t.accent } else { t.border_contrast });
    if indeterminate {
        visual = visual.child(el().w(8.0).h(2.0).radius(1.0).fill(t.text_on_accent));
    } else if checked {
        visual = visual.child(icon(&icons::CHECK, 10.0).color(t.text_on_accent));
    }
    let mut hit = el()
        .key(key)
        .role("checkbox")
        .size(20.0, 20.0)
        .radius(RADIUS_SM)
        .center()
        .cursor(Cursor::Pointer)
        .hover_fill(t.hover_overlay)
        .press_scale(0.94)
        .on_press(on_press)
        .child(visual);
    if indeterminate {
        hit = hit.checked_mixed();
    } else if checked {
        hit = hit.checked(true);
    } else {
        hit = hit.checked(false);
    }
    hit
}

/// The boxed field frame both inputs share: Rune's input elevation, a crisp 1px focus ring
/// drawn just inside the box, and contents that stop at their padding.
fn field_frame(t: &GitTheme, body: El) -> El {
    let k = kit(t.dark);
    let frame = col()
        .w_full()
        .min_w(0.0)
        .radius(RADIUS)
        .fill(t.raised_bg)
        .focus_within_ring(1.0, -1.0, t.focus)
        .child(body);
    if t.dark {
        k.elevate(frame, k.elevation.input())
    } else {
        frame.border(1.0, t.border.mix(t.border_contrast, 0.35))
    }
}

/// Compact single-line text field: 26px tall, 8px inner padding, value clipped at the padding
/// (as an input cuts its own text) so long text never runs into the border.
pub fn input_box<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    access: fn(&mut S) -> &mut TextEdit,
) -> El {
    input_with_trailing(t, key, edit, placeholder, access, None, None::<fn(&mut S)>)
}

/// [`input_box`] with [`El::autofocus`] applied directly to the inner text input.
pub fn input_box_autofocus<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    access: fn(&mut S) -> &mut TextEdit,
) -> El {
    input_field(
        t,
        key,
        edit,
        placeholder,
        access,
        None,
        None::<fn(&mut S)>,
        true,
    )
}

/// input_box with a trailing slot inside the box (a counter, a clear button), kept clear of the
/// clipped value by a 6px gap; on_submit runs when Return is pressed in it (a form's default
/// action).
pub fn input_with_trailing<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    access: fn(&mut S) -> &mut TextEdit,
    trailing: Option<El>,
    on_submit: Option<impl Fn(&mut S) + 'static>,
) -> El {
    input_field(
        t,
        key,
        edit,
        placeholder,
        access,
        trailing,
        on_submit,
        false,
    )
}

/// input_box that runs on_submit when Return is pressed in it (a search that reaches past the
/// loaded rows, a form's default action).
pub fn submit_input<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    access: fn(&mut S) -> &mut TextEdit,
    on_submit: impl Fn(&mut S) + 'static,
) -> El {
    input_field(
        t,
        key,
        edit,
        placeholder,
        access,
        None,
        Some(on_submit),
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn input_field<S: 'static, F: Fn(&mut S) + 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    access: fn(&mut S) -> &mut TextEdit,
    trailing: Option<El>,
    on_submit: Option<F>,
    autofocus: bool,
) -> El {
    let key: String = key.into();
    let placeholder: String = placeholder.into();
    let mut field = text_input(edit, FONT_UI)
        .key(key)
        .label(placeholder.clone())
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .single_line()
        .no_focus_ring()
        .color(t.text)
        .placeholder(placeholder, t.text_muted)
        .caret(t.text, t.accent.alpha(0.35))
        .on_edit(access);
    if autofocus {
        field = field.autofocus();
    }
    if let Some(on_submit) = on_submit {
        field = field.on_submit(move |s: &mut S, _| on_submit(s));
    }
    let value = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y()
        .clip_rounded(0.0)
        .child(field);
    let mut line = row()
        .w_full()
        .min_w(0.0)
        .h(CONTROL_HEIGHT)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .child(value);
    if let Some(trailing) = trailing {
        line = line.pr(4.0).child(trailing);
    }
    field_frame(t, line)
}

/// Multi-line text area in the same frame, with wrapped text clipped to its padding.
pub fn textarea_box<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    min_h: f32,
    access: fn(&mut S) -> &mut TextEdit,
) -> El {
    textarea_with_footer(t, key, edit, placeholder, min_h, access, None)
}

/// textarea_box with a footer row inside the same bordered box under a hairline
/// (GitHub Desktop's description action bar).
pub fn textarea_with_footer<S: 'static>(
    t: &GitTheme,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    min_h: f32,
    access: fn(&mut S) -> &mut TextEdit,
    footer: Option<El>,
) -> El {
    let key: String = key.into();
    let placeholder: String = placeholder.into();
    let field = text_input(edit, FONT_UI)
        .key(key)
        .label(placeholder.clone())
        .w_full()
        .min_w(0.0)
        .no_focus_ring()
        .color(t.text)
        .placeholder(placeholder, t.text_muted)
        .caret(t.text, t.accent.alpha(0.35))
        .on_edit(access)
        .on_submit(move |s: &mut S, _| {
            access(s).insert("\n");
        });
    let max_h = if footer.is_some() { 150.0 } else { 240.0 };
    let mut body = col().w_full().min_w(0.0).child(
        col()
            .w_full()
            .min_w(0.0)
            .min_h(min_h)
            .max_h(max_h)
            .px(8.0)
            .py(6.0)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .child(field),
    );
    if let Some(footer) = footer {
        body = body.child(
            row()
                .w_full()
                .h(28.0)
                .px(4.0)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_muted)
                .child(footer),
        );
    }
    field_frame(t, body)
}

/// Count badge: a small pill with tabular numerals.
pub fn count_badge(_t: &GitTheme, value: impl Into<String>, bg: Color, fg: Color) -> El {
    let value: String = value.into();
    row()
        .h(16.0)
        .min_w(16.0)
        .px(5.0)
        .center()
        .radius(8.0)
        .fill(bg)
        .child(text(value).font(FONT_XS).color(fg))
}

/// Keyboard shortcut chip (single keycap or combined chord).
pub fn kbd(t: &GitTheme, keys: impl Into<String>) -> El {
    let keys: String = keys.into();
    let chip = row()
        .h(18.0)
        .min_w(18.0)
        .px(4.0)
        .center()
        .radius(RADIUS_SM)
        .fill(if t.dark {
            t.box_alt_bg
        } else {
            Color::srgb(0xf6f8fa)
        })
        .border(1.0, t.border)
        .child(text(keys).font(FONT_SM_NUM).color(t.text_secondary));
    if t.dark {
        chip
    } else {
        chip.box_shadow(rune::Shadow {
            y: 1.0,
            blur: 0.0,
            spread: 0.0,
            color: t.border_muted,
            ..Default::default()
        })
    }
}

/// Separate keycap chips for a multi-key shortcut (e.g. `[⌘] [⇧] [A]`).
pub fn kbd_chord(t: &GitTheme, keys: &[&str]) -> El {
    let mut r = row().gap(3.0).center_y();
    for key in keys {
        r = r.child(kbd(t, *key));
    }
    r
}

/// Deterministic avatar circle with initials, tinted from Rune's step-9 colour scales.
#[allow(dead_code)]
pub fn avatar_badge(name: &str, size: f32) -> El {
    avatar_badge_themed(name, size, true)
}

/// Deterministic avatar circle with initials, tinted from Rune's step-9 colour scales for `dark`
/// or light mode, choosing high-contrast foreground ink against the resolved fill.
pub fn avatar_badge_themed(name: &str, size: f32, _dark: bool) -> El {
    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
        .chars()
        .take(2)
        .collect();
    let initials = if initials.is_empty() {
        "?".to_string()
    } else {
        initials
    };
    let mut hash: u32 = 2166136261;
    for b in name.bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    const PALETTE: [u32; 8] = [
        0x0969da, 0x1f883d, 0x8250df, 0xcf222e, 0x9a6700, 0x0550ae, 0x1b7c83, 0xbc4c00,
    ];
    let bg = Color::srgb(PALETTE[(hash as usize) % PALETTE.len()]);
    let fg = Color::WHITE;
    row()
        .size(size, size)
        .radius(size * 0.5)
        .center()
        .fill(bg)
        .child(
            text(initials)
                .font(TextStyle::new((size * 0.42).max(7.5), 600.0).tracking(0.2))
                .color(fg),
        )
}

/// Rune's segmented control track: a layer_01 well with a hairline, 2px inset for segments.
pub fn segmented_track(t: &GitTheme, key: impl Into<String>) -> El {
    let key: String = key.into();
    let c = &kit(t.dark).c;
    row()
        .key(key)
        .h(24.0)
        .padding(2.0)
        .gap(2.0)
        .radius(RADIUS)
        .fill(if t.dark { c.layer_01 } else { c.layer_02 })
        .border(1.0, t.border_muted)
}

/// One segment of segmented_track: the chosen one lifts to bg_base with a 0.5px ring.
pub fn segment(t: &GitTheme, key: impl Into<String>, label: impl Into<String>, active: bool) -> El {
    let key: String = key.into();
    let label: String = label.into();
    let mut seg = row()
        .key(key)
        .h_full()
        .px(9.0)
        .center()
        .radius(RADIUS_SM)
        .cursor(Cursor::Pointer)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .child(
            text(label)
                .font(if active { FONT_UI_MEDIUM } else { FONT_UI })
                .color(if active { t.text } else { t.text_secondary })
                .group_color(t.text),
        )
        .hover_group();
    if active {
        seg = seg.fill(t.raised_bg).box_shadow(rune::Shadow {
            spread: 0.5,
            color: t.border_contrast,
            ..Default::default()
        });
    } else {
        seg = seg.hover_fill(t.hover_overlay);
    }
    seg
}

/// A repository path as GitHub Desktop's path labels draw it: the directory in a quieter ink,
/// the file name in name_ink at name_weight, cut from the front ("…/src/diff_view.rs") so the
/// file name always survives, in one text so no gap opens between the two.
pub fn path_text(path: &str, dir_ink: Color, name_ink: Color, name_weight: f32) -> El {
    let cut = path.rfind('/').map_or(0, |i| i + 1);
    let mut dir = rune::Span::new(0, cut);
    dir.color = Some(dir_ink);
    let mut name = rune::Span::new(cut, path.len());
    name.color = Some(name_ink);
    name.weight = Some(name_weight);
    text(path.to_string())
        .font(FONT_UI)
        .color(name_ink)
        .spans(vec![dir, name])
        .truncate_head()
        .min_w(0.0)
}

/// The sidebar's right hairline, laid over the sidebar's own content (whose fills would cover a
/// border) and reaching up over the tab bar, so it continues the toolbar's repository divider in
/// one straight line from the toolbar to the window's bottom edge.
pub fn sidebar_divider(t: &GitTheme) -> El {
    el().key("sidebar-divider")
        .pin(None, Some(-TAB_BAR_HEIGHT), Some(0.0), Some(0.0))
        .w(1.0)
        .fill(t.border)
}

/// Crisp 1px vertical hairline.
pub fn v_divider(t: &GitTheme) -> El {
    el().w(1.0).h_full().fill(t.border)
}
