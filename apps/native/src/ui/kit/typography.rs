//! Bundled defaults and searchable device-local typography preferences.
use super::*;
use gpui_component::{Theme, select::SelectItem};
use std::borrow::Cow;

struct RegisteredFonts;
impl gpui::Global for RegisteredFonts {}

pub(in crate::ui) fn register_fonts(cx: &mut App) {
    if cx.has_global::<RegisteredFonts>() {
        return;
    }
    // GPUI renders a variable font at its default instance only, so markdown
    // bold and semibold headings need static weights registered alongside it.
    if let Err(error) = cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-Variable.ttf")),
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-Italic.ttf")),
        Cow::Borrowed(include_bytes!("../../../assets/fonts/Inter-BoldItalic.ttf")),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/JetBrainsMono-Variable.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/JetBrainsMono-Bold.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/JetBrainsMonoInline-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/JetBrainsMonoInline-Bold.ttf"
        )),
    ]) {
        log_font_error(error);
    }
    cx.set_global(RegisteredFonts);
}

/// JetBrains Mono with glyphs drawn at 90% inside the same em and line
/// metrics: desktop inline code is 0.9em, but GPUI shapes a line at one size.
/// Only used while the code font is the bundled JetBrains Mono.
pub(in crate::ui) const INLINE_CODE_FAMILY: &str = "JetBrains Mono Inline";

/// The inline-code family for the current code font, if a smaller twin exists.
pub(in crate::ui) fn inline_code_family(mono: &SharedString) -> Option<SharedString> {
    (mono.as_ref() == "JetBrains Mono").then(|| INLINE_CODE_FAMILY.into())
}

/// Font families offered in the pickers. Hidden system faces start with "."
/// and the inline-code face is an implementation detail, not a choice.
fn pickable(name: &str) -> bool {
    !name.starts_with('.') && !name.trim().is_empty() && name != INLINE_CODE_FAMILY
}

fn log_font_error(error: anyhow::Error) {
    eprintln!("Could not register native fonts; using platform fallbacks: {error}");
}

#[derive(Clone)]
pub(in crate::ui) struct FontChoice {
    family: String,
    label: String,
}

impl SelectItem for FontChoice {
    type Value = String;
    fn title(&self) -> SharedString {
        self.label.clone().into()
    }
    fn value(&self) -> &String {
        &self.family
    }
    fn matches(&self, query: &str) -> bool {
        self.label.to_lowercase().contains(&query.to_lowercase())
    }
}

pub(in crate::ui) struct FontControls {
    pub interface: Entity<SelectState<SearchableVec<FontChoice>>>,
    pub code: Entity<SelectState<SearchableVec<FontChoice>>>,
    /// Installed families, listed on first need: the pickers in Settings,
    /// or a chosen font that is not bundled. Listing every system font is
    /// slow (DirectWrite on Windows) and most launches never need it.
    available: std::cell::OnceCell<Vec<String>>,
    /// The pickers hold the whole list (Settings has been opened).
    filled: std::cell::Cell<bool>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl FontControls {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        register_fonts(cx);
        let available: Vec<String> = Vec::new();
        let interface = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(items(&available, "Inter")),
                None,
                window,
                cx,
            )
            .searchable(true)
        });
        let code = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(items(&available, "JetBrains Mono")),
                None,
                window,
                cx,
            )
            .searchable(true)
        });
        let mut subscriptions = Vec::new();
        for (picker, code_font) in [(&interface, false), (&code, true)] {
            subscriptions.push(cx.subscribe_in(
                picker,
                window,
                move |this, _, event: &SelectEvent<SearchableVec<FontChoice>>, window, cx| {
                    let SelectEvent::Confirm(Some(family)) = event else {
                        return;
                    };
                    if code_font {
                        this.settings.code_font = family.clone();
                    } else {
                        this.settings.interface_font = family.clone();
                    }
                    this.apply_typography(cx);
                    this.save_settings(cx);
                    window.refresh();
                },
            ));
        }
        let controls = Self {
            interface,
            code,
            available: std::cell::OnceCell::new(),
            filled: std::cell::Cell::new(false),
            _subscriptions: subscriptions,
        };
        controls.sync(&Settings::default(), window, cx);
        controls
    }

    fn available(&self, cx: &App) -> &[String] {
        self.available.get_or_init(|| {
            let mut available = cx.text_system().all_font_names();
            available.extend(["Inter".into(), "JetBrains Mono".into()]);
            available.retain(|name| pickable(name));
            available.sort();
            available.dedup();
            available
        })
    }

    /// Give the pickers every installed family; Settings calls this when it
    /// opens, the first time anything shows them.
    pub fn fill(&self, settings: &Settings, window: &mut Window, cx: &mut Context<Workspace>) {
        if !self.filled.replace(true) {
            self.sync(settings, window, cx);
        }
    }

    pub fn sync(&self, settings: &Settings, window: &mut Window, cx: &mut Context<Workspace>) {
        let available = if self.filled.get() {
            self.available(cx).to_vec()
        } else {
            Vec::new()
        };
        for (picker, family) in [
            (&self.interface, &settings.interface_font),
            (&self.code, &settings.code_font),
        ] {
            picker.update(cx, |picker, cx| {
                picker.set_items(SearchableVec::new(items(&available, family)), window, cx);
                picker.set_selected_value(family, window, cx);
            });
        }
    }

    pub(in crate::ui) fn resolved(&self, family: &str, fallback: &str, cx: &App) -> SharedString {
        if family.is_empty() {
            if fallback == "JetBrains Mono" {
                mono_font().into()
            } else {
                ".SystemUIFont".into()
            }
        } else if matches!(family, "Inter" | "JetBrains Mono")
            || self.available(cx).iter().any(|name| name == family)
        {
            family.to_owned().into()
        } else {
            fallback.to_owned().into()
        }
    }
}

fn items(available: &[String], selected: &str) -> Vec<FontChoice> {
    let mut choices = vec![FontChoice {
        family: String::new(),
        label: "System default".into(),
    }];
    for family in ["Inter", "JetBrains Mono"] {
        choices.push(FontChoice {
            family: family.into(),
            label: format!("{family} · bundled"),
        });
    }
    choices.extend(
        available
            .iter()
            .filter(|name| !matches!(name.as_str(), "Inter" | "JetBrains Mono"))
            .map(|name| FontChoice {
                family: name.clone(),
                label: name.clone(),
            }),
    );
    if !selected.is_empty() && !choices.iter().any(|choice| choice.family == selected) {
        choices.push(FontChoice {
            family: selected.into(),
            label: format!("{selected} · unavailable"),
        });
    }
    choices
}

impl Workspace {
    pub(in crate::ui) fn apply_typography(&mut self, cx: &mut Context<Self>) {
        let count = self.view.conversation.transcript.rows.len();
        let anchor = if self.follow {
            ListOffset {
                item_ix: count,
                offset_in_item: px(0.),
            }
        } else {
            self.scroll_anchor()
        };
        let interface = self
            .fonts
            .resolved(&self.settings.interface_font, "Inter", cx);
        let mono = self
            .fonts
            .resolved(&self.settings.code_font, "JetBrains Mono", cx);
        let theme = Theme::global_mut(cx);
        theme.font_family = interface;
        theme.mono_font_family = mono;
        theme.font_size = px(self.settings.text_size.clamp(12, 20) as f32);
        theme.mono_font_size = px((self.settings.text_size.clamp(12, 20) as f32 - 2.).max(12.));
        self.list.splice(0..count, count);
        self.list.scroll_to(anchor);
        // A popped-out viewer draws in its own window from these settings.
        self.refresh_popout(cx);
        self.refresh_terminals(cx);
        self.refresh_browsers(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_code_face_follows_bundled_mono_and_stays_out_of_pickers() {
        assert_eq!(
            inline_code_family(&"JetBrains Mono".into()),
            Some(INLINE_CODE_FAMILY.into())
        );
        // Any other code font keeps the theme mono at full size.
        assert_eq!(inline_code_family(&"Menlo".into()), None);
        assert_eq!(inline_code_family(&"Fira Code".into()), None);
        assert!(!pickable(INLINE_CODE_FAMILY));
        assert!(!pickable(".SystemUIFont"));
        assert!(pickable("JetBrains Mono"));
        assert!(pickable("Inter"));
    }
}
