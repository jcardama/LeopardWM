//! The DWM thumbnails the strip is made of.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use leopardwm_core_layout::{Rect, WindowId};
use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;

use super::camera::Frame;
use super::picture::{workspace_label_style, LabelPlate, Picture, Subject, WorkspaceLabelSubject};
use super::StripTabs;
use crate::placement::frame_rect_to_visible_rect;
use crate::thumbnail::{self, ThumbnailHandle};

pub(super) const OPAQUE: u8 = 255;

const SHADE_PICTURE_SIZE: (i32, i32) = (4, 4);
/// Sample the inner 2x2 of the 4x4 shade picture so DWM filtering never
/// touches the outer edge pixels.
const SHADE_CROP: Rect = Rect {
    x: 1,
    y: 1,
    width: 2,
    height: 2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    /// Full-size wallpaper below the tint; never the real application windows.
    WallpaperBackdrop,
    /// Translucent background, below every workspace and window.
    Backdrop,
    /// The desktop behind the workspace with this index.
    Wallpaper(usize),
    Window(WindowId),
    /// The focus border slot paired with a window; only the focused window's
    /// slot is shown.
    Border(WindowId),
    /// The tab strip whose first tab stands for this window.
    TabStrip(WindowId),
    /// One side (0..4: top, bottom, left, right) of the shade outside the view.
    Shade(usize),
    /// The workspace label above the workspace with this index.
    WorkspaceLabel(usize),
}

impl Source {
    /// Whether it is shown through a [`Picture`].
    fn is_picture(self) -> bool {
        matches!(
            self,
            Self::Backdrop
                | Self::Border(_)
                | Self::TabStrip(_)
                | Self::Shade(_)
                | Self::WorkspaceLabel(_)
        )
    }

    /// Maps all borders and shade sides to their single shared [`Picture`].
    fn picture_key(self) -> Source {
        match self {
            Self::Border(_) => Self::Border(0),
            Self::Shade(_) => Self::Shade(0),
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    source: Source,
    rect: Rect,
    visible: bool,
}

struct Slot {
    source: Source,
    /// `None` when DWM refused it; the slot still holds its place in the order.
    handle: Option<ThumbnailHandle>,
    crop: Option<Rect>,
    visible: bool,
}

/// Every thumbnail on the overlay. DWM draws them in the order they were
/// registered and offers no way to change it.
pub(super) struct Thumbnails {
    overlay: isize,
    /// The shell's desktop window, whose picture is the wallpaper.
    desktop: WindowId,
    work_area: Rect,
    wallpaper_crop: Rect,
    /// Back to front.
    slots: Vec<Slot>,
    /// Lowest slot index whose crop changed from `Some` to `None`, so DWM
    /// clears its retained `rcSource` via re-registration on the next `draw`.
    reregister_from: usize,
    /// Sources that failed since the overlay opened. They are not tried again,
    /// which also keeps the log to one warning each.
    failed: HashSet<Source>,
    /// Pictures the open overlay has needed so far, `None` for those whose
    /// window could not be created.
    pictures: HashMap<Source, Option<Picture>>,
    scale_factor: f64,
    high_contrast: bool,
}

impl Thumbnails {
    pub(super) fn new(overlay: isize) -> Self {
        Self {
            overlay,
            desktop: 0,
            work_area: Rect::new(0, 0, 0, 0),
            wallpaper_crop: Rect::new(0, 0, 0, 0),
            slots: Vec::new(),
            reregister_from: usize::MAX,
            failed: HashSet::new(),
            pictures: HashMap::new(),
            scale_factor: 1.0,
            high_contrast: false,
        }
    }

    /// Get ready to show `work_area` (screen coordinates).
    pub(super) fn open(&mut self, work_area: Rect) {
        self.desktop = unsafe { GetShellWindow() }.0 as WindowId;
        self.work_area = work_area;
        self.wallpaper_crop = wallpaper_crop(work_area, thumbnail::virtual_screen_origin());
        self.scale_factor = monitor_scale_factor(work_area);
        self.failed.clear();
        self.slots.retain(|slot| slot.handle.is_some());
        self.reregister_from = usize::MAX;
        self.measure();
    }

    /// Unregister everything. The overlay must be hidden by now, or DWM
    /// composites it once more with only its backdrop.
    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.reregister_from = usize::MAX;
        self.pictures.clear();
    }

    /// Read the crops again, as windows may have been resized or restyled.
    pub(super) fn measure(&mut self) {
        let high_contrast = crate::is_high_contrast_enabled();
        self.high_contrast = high_contrast;
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let next = match slot.source {
                Source::Window(window_id) => slot
                    .handle
                    .as_ref()
                    .and_then(|handle| measure_window(handle, window_id, high_contrast)),
                other => fixed_crop(other, self.wallpaper_crop),
            };
            if slot.handle.is_some() && apply_crop(slot, next) {
                self.reregister_from = self.reregister_from.min(index);
            }
        }
    }

    /// Put everything where `frame` has it, registering what is missing.
    /// When `on_screen` is true and at least one replacement thumbnail is
    /// registered, calls `on_reregister` after registering the invisible
    /// replacements and measuring them, before the tight handover pass.
    pub(super) fn draw(&mut self, frame: &Frame, on_screen: bool, on_reregister: impl FnOnce()) {
        self.paint_pictures(frame, self.high_contrast);
        let has_border_slots = frame.border.is_some()
            || self
                .pictures
                .get(&Source::Border(0))
                .is_some_and(Option::is_some);
        let mut wanted = contents(frame, self.high_contrast, has_border_slots);
        wanted.retain(|want| {
            !want.source.is_picture()
                || self
                    .pictures
                    .get(&want.source.picture_key())
                    .is_some_and(Option::is_some)
        });
        let kept = kept_slots(self.slots.iter().map(|slot| slot.source), &wanted)
            .min(self.reregister_from);
        self.reregister_from = usize::MAX;
        // Unregistered only once the replacements are in place, so that DWM
        // cannot composite a frame with holes.
        let mut replaced = self.slots.split_off(kept);
        let mut registered_any = false;
        if kept < wanted.len() {
            for want in &wanted[kept..] {
                let handle = self.register(want.source);
                registered_any |= handle.is_some();
                self.slots.push(Slot {
                    source: want.source,
                    handle,
                    crop: None,
                    visible: false,
                });
            }
            self.measure();
        }
        if on_screen && registered_any {
            on_reregister();
        }
        let mut replaced_by_source: HashMap<Source, usize> = if kept < wanted.len() {
            replaced
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.visible && slot.handle.is_some())
                .map(|(idx, slot)| (slot.source, idx))
                .collect()
        } else {
            HashMap::new()
        };
        let mut hide_replaced = |source: Source| {
            let Some(old_idx) = replaced_by_source.remove(&source) else {
                return;
            };
            let old = &mut replaced[old_idx];
            if let Some(old_handle) = &old.handle {
                if old.visible {
                    let _ = thumbnail::hide(old_handle.as_isize());
                    old.visible = false;
                }
            }
        };
        for (index, (slot, want)) in self.slots.iter_mut().zip(wanted).enumerate() {
            let Some(handle) = &slot.handle else {
                continue;
            };
            if !want.visible {
                if slot.visible {
                    if let Err(error) = thumbnail::hide(handle.as_isize()) {
                        tracing::warn!(
                            "overview thumbnail hide({:?}) failed: {error}",
                            slot.source
                        );
                        self.failed.insert(slot.source);
                        slot.handle = None;
                    }
                    slot.visible = false;
                }
                if index >= kept {
                    hide_replaced(slot.source);
                }
                continue;
            }
            // DWM rejects empty rects, which small windows can shrink to.
            let rect = Rect::new(
                want.rect.x,
                want.rect.y,
                want.rect.width.max(1),
                want.rect.height.max(1),
            );
            let picture = self
                .pictures
                .get(&slot.source.picture_key())
                .and_then(Option::as_ref);
            let opacity = picture.map_or(OPAQUE, Picture::opacity);
            let updated =
                thumbnail::update_cropped(handle.as_isize(), rect, slot.crop, opacity, true);
            match updated {
                Ok(()) => {
                    slot.visible = true;
                    if index >= kept {
                        hide_replaced(slot.source);
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        "overview thumbnail update({:?}) failed: {error}",
                        slot.source
                    );
                    self.failed.insert(slot.source);
                    slot.handle = None;
                    slot.visible = false;
                }
            }
        }
        drop(replaced);
    }

    /// Have everything ready that `frame` shows through a picture.
    fn paint_pictures(&mut self, frame: &Frame, high_contrast: bool) {
        if translucent_backdrop(frame, high_contrast) {
            self.paint(
                Source::Backdrop,
                SHADE_PICTURE_SIZE,
                Subject::Backdrop {
                    color_bgr: frame.backdrop_bgr,
                    opacity: frame.background_opacity,
                },
            );
        }
        if let Some(border) = frame.border {
            self.paint(
                Source::Border(0),
                border.size,
                Subject::Border(border.style),
            );
        }
        for tab_strip in &frame.tab_strips {
            let subject = Subject::TabStrip(Arc::clone(&tab_strip.strip));
            self.paint(tab_strip_source(&tab_strip.strip), tab_strip.size, subject);
        }
        if !high_contrast {
            self.paint(
                Source::Shade(0),
                SHADE_PICTURE_SIZE,
                Subject::Shade(frame.backdrop_bgr),
            );
        }
        let plate = translucent_backdrop(frame, high_contrast)
            .then(|| LabelPlate::new(frame.backdrop_bgr, self.scale_factor));
        for label in &frame.workspace_labels {
            let style = workspace_label_style(label.active, frame.backdrop_bgr, high_contrast);
            let subject = Subject::WorkspaceLabel(WorkspaceLabelSubject {
                text: label.label.clone(),
                font_px: label.font_px,
                style,
                plate,
            });
            self.paint(
                Source::WorkspaceLabel(label.workspace_index),
                (label.rect.width, label.rect.height),
                subject,
            );
        }
    }

    fn paint(&mut self, source: Source, (width, height): (i32, i32), subject: Subject) {
        let picture = self.pictures.entry(source).or_insert_with(|| {
            Picture::new()
                .inspect_err(|error| {
                    tracing::warn!("overview picture of {source:?} unavailable: {error}");
                })
                .ok()
        });
        if let Some(picture) = picture {
            let (x, y) = (self.work_area.x, self.work_area.y);
            picture.paint(Rect::new(x, y, width.max(1), height.max(1)), subject);
        }
    }

    fn register(&mut self, source: Source) -> Option<ThumbnailHandle> {
        if self.failed.contains(&source) {
            return None;
        }
        let window_id = match source {
            Source::WallpaperBackdrop | Source::Wallpaper(_) => self.desktop,
            Source::Window(window_id) => window_id,
            Source::Backdrop
            | Source::Border(_)
            | Source::TabStrip(_)
            | Source::Shade(_)
            | Source::WorkspaceLabel(_) => self
                .pictures
                .get(&source.picture_key())?
                .as_ref()?
                .window_id(),
        };
        thumbnail::register_for_window(self.overlay, window_id)
            .inspect_err(|error| {
                tracing::warn!("overview thumbnail register({source:?}) failed: {error}");
                self.failed.insert(source);
            })
            .ok()
    }
}

/// Switching tabs keeps the first one, so the strip is only painted again.
fn tab_strip_source(strip: &StripTabs) -> Source {
    Source::TabStrip(strip.tabs.first().map_or(0, |tab| tab.window_id))
}

/// Effective DPI scale factor for the monitor showing `work_area`.
pub(super) fn monitor_scale_factor(work_area: Rect) -> f64 {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    let rect = RECT {
        left: work_area.x,
        top: work_area.y,
        right: work_area.x.saturating_add(work_area.width),
        bottom: work_area.y.saturating_add(work_area.height),
    };
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
    }
    let raw = f64::from(dpi_x) / 96.0;
    if raw.is_finite() && raw > 0.0 {
        raw.clamp(1.0, 8.0)
    } else {
        1.0
    }
}

/// Crop for sources whose source rect does not depend on querying a live window.
fn fixed_crop(source: Source, wallpaper_crop: Rect) -> Option<Rect> {
    match source {
        Source::WallpaperBackdrop | Source::Wallpaper(_) => Some(wallpaper_crop),
        Source::Backdrop | Source::Shade(_) => Some(SHADE_CROP),
        Source::Window(_) | Source::Border(_) | Source::TabStrip(_) | Source::WorkspaceLabel(_) => {
            None
        }
    }
}

/// Update a slot's crop, returning true when a previously set crop is cleared
/// (DWM retains the old `rcSource` unless the thumbnail is re-registered).
fn apply_crop(slot: &mut Slot, next: Option<Rect>) -> bool {
    let cleared = slot.crop.is_some() && next.is_none();
    slot.crop = next;
    cleared
}

/// What `frame` shows, back to front. The border and tab strip travel with
/// their owning window, so windows drawn in front cover both and a tabbed
/// column drawn in front of a float keeps its tabs above that float. The shade
/// sits above all windows to dim what lies outside the active view, and
/// workspace number labels sit last on top of the shade.
fn contents(frame: &Frame, high_contrast: bool, has_border_slots: bool) -> Vec<Wanted> {
    // Composite the tint over the wallpaper thumbnail, not over a transparent
    // host that would expose the original full-size application windows.
    let backdrop = translucent_backdrop(frame, high_contrast).then_some([
        Wanted {
            source: Source::WallpaperBackdrop,
            rect: frame.backdrop_rect,
            visible: true,
        },
        Wanted {
            source: Source::Backdrop,
            rect: frame.backdrop_rect,
            visible: true,
        },
    ]);
    let wallpapers = frame.workspaces.iter().map(|workspace| Wanted {
        source: Source::Wallpaper(workspace.workspace_index),
        rect: workspace.rect,
        visible: true,
    });
    let windows = frame.windows.iter().flat_map(|window| {
        let border = has_border_slots.then(|| {
            let focused = frame
                .border
                .filter(|border| border.window_id == window.window_id);
            Wanted {
                source: Source::Border(window.window_id),
                rect: focused.map_or(window.rect, |border| border.rect),
                visible: focused.is_some(),
            }
        });
        let tab_strip = frame
            .tab_strips
            .iter()
            .find(|ts| ts.window_id == window.window_id)
            .map(|ts| Wanted {
                source: tab_strip_source(&ts.strip),
                rect: ts.rect,
                visible: true,
            });
        std::iter::once(Wanted {
            source: Source::Window(window.window_id),
            rect: window.rect,
            visible: true,
        })
        .chain(border)
        .chain(tab_strip)
    });
    let shade = (!high_contrast)
        .then_some(frame.shade)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(side, rect)| Wanted {
            source: Source::Shade(side),
            rect,
            visible: rect.width > 0 && rect.height > 0,
        });
    let labels = frame.workspace_labels.iter().map(|label| Wanted {
        source: Source::WorkspaceLabel(label.workspace_index),
        rect: label.rect,
        visible: true,
    });
    backdrop
        .into_iter()
        .flatten()
        .chain(wallpapers)
        .chain(windows)
        .chain(shade)
        .chain(labels)
        .collect()
}

fn translucent_backdrop(frame: &Frame, high_contrast: bool) -> bool {
    frame.background_opacity < OPAQUE && !high_contrast
}

/// How many registered sources can stay. From the first difference on, all
/// have to be registered again to end up in the wanted order.
fn kept_slots(registered: impl Iterator<Item = Source>, wanted: &[Wanted]) -> usize {
    registered
        .zip(wanted)
        .take_while(|(registered, wanted)| *registered == wanted.source)
        .count()
}

/// The part of the desktop window behind `work_area`. That window spans the
/// virtual screen, whose origin is negative when a monitor lies left of or
/// above the primary one.
fn wallpaper_crop(work_area: Rect, virtual_origin: (i32, i32)) -> Rect {
    thumbnail::screen_to_host_client(work_area, virtual_origin)
}

fn measure_window(
    handle: &ThumbnailHandle,
    window_id: WindowId,
    high_contrast: bool,
) -> Option<Rect> {
    let source = thumbnail::source_size(handle.as_isize())?;
    let frame = crate::get_window_chrome_rect(window_id)?;
    window_crop(
        source,
        (frame.width, frame.height),
        crate::get_window_invisible_insets(window_id),
        high_contrast,
    )
}

/// The visible part of a thumbnail source, which is what the layout rects
/// describe. Only a source as large as the window's `frame` includes the
/// invisible resize borders. Any other must be left without a crop: DWM leaves
/// the borders out by itself, but counts a crop from the frame's corner.
fn window_crop(
    source: (i32, i32),
    frame: (i32, i32),
    insets: (i32, i32, i32, i32),
    high_contrast: bool,
) -> Option<Rect> {
    let whole = Rect::new(0, 0, source.0, source.1);
    let visible = frame_rect_to_visible_rect(whole, insets, high_contrast);
    (source == frame && visible.width > 0 && visible.height > 0).then_some(visible)
}

#[cfg(test)]
mod tests {
    use super::super::camera::{
        BorderFrame, TabStripFrame, WindowFrame, WorkspaceFrame, WorkspaceLabelFrame,
    };
    use super::super::{StripBorder, StripTab};
    use super::*;
    use crate::border::BorderPosition;
    use crate::tab_strip::{TabLabel, TabStripColors};

    const RECT: Rect = Rect {
        x: 0,
        y: 0,
        width: 10,
        height: 10,
    };

    fn sources(workspaces: &[usize], windows: &[u64]) -> Vec<Wanted> {
        let f = frame(workspaces, windows);
        contents(&f, false, f.border.is_some())
    }

    fn order_of(wanted: &[Wanted]) -> Vec<Source> {
        wanted.iter().map(|w| w.source).collect()
    }

    fn frame(workspaces: &[usize], windows: &[u64]) -> Frame {
        Frame {
            workspaces: workspaces
                .iter()
                .map(|&workspace_index| WorkspaceFrame {
                    workspace_index,
                    rect: RECT,
                })
                .collect(),
            windows: windows
                .iter()
                .map(|&window_id| WindowFrame {
                    window_id,
                    rect: RECT,
                })
                .collect(),
            tab_strips: Vec::new(),
            border: None,
            shade: [Rect::new(0, 0, 0, 0); 4],
            workspace_labels: Vec::new(),
            backdrop_bgr: 0,
            background_opacity: OPAQUE,
            backdrop_rect: RECT,
        }
    }

    #[test]
    fn translucent_backdrop_stays_behind_windows_and_high_contrast_stays_opaque() {
        let mut frame = frame(&[0], &[1, 2]);
        let opaque = contents(&frame, false, false);
        assert!(!opaque
            .iter()
            .any(|want| matches!(want.source, Source::WallpaperBackdrop | Source::Backdrop)));
        for opacity in [0, 50] {
            frame.background_opacity = opacity;
            let translucent = contents(&frame, false, false);
            assert_eq!(
                translucent[0],
                Wanted {
                    source: Source::WallpaperBackdrop,
                    rect: RECT,
                    visible: true,
                }
            );
            assert_eq!(
                translucent[1],
                Wanted {
                    source: Source::Backdrop,
                    rect: RECT,
                    visible: true,
                }
            );
            assert_eq!(&translucent[2..], opaque.as_slice());
            assert_eq!(
                contents(&frame, true, false),
                contents(&frame_with_opacity(&frame, 255), true, false)
            );
        }
        frame.background_opacity = 255;
        assert_eq!(contents(&frame, false, false), opaque);
    }

    #[test]
    fn backdrop_uses_native_wallpaper_and_monitor_crop() {
        let crop = Rect::new(1920, 40, 1920, 1040);
        assert!(!Source::WallpaperBackdrop.is_picture());
        assert_eq!(fixed_crop(Source::WallpaperBackdrop, crop), Some(crop));
        assert_eq!(fixed_crop(Source::Backdrop, crop), Some(SHADE_CROP));
    }

    fn frame_with_opacity(frame: &Frame, opacity: u8) -> Frame {
        let mut frame = frame.clone();
        frame.background_opacity = opacity;
        frame
    }

    fn focused(window_id: u64) -> Vec<Wanted> {
        let mut frame = frame(&[0], &[1, 2, 3]);
        frame.border = Some(BorderFrame {
            window_id,
            rect: RECT,
            size: (20, 20),
            style: StripBorder {
                color_bgr: 0,
                width: 2,
                position: BorderPosition::Inside,
                corner_radius: 8.0,
            },
        });
        contents(&frame, false, true)
    }

    fn kept(old: &[Wanted], new: &[Wanted]) -> usize {
        kept_slots(old.iter().map(|w| w.source), new)
    }

    #[test]
    fn wallpapers_lie_behind_all_windows() {
        let order = order_of(&sources(&[0, 2], &[7, 5]));
        assert_eq!(
            order,
            [
                Source::Wallpaper(0),
                Source::Wallpaper(2),
                Source::Window(7),
                Source::Window(5),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
            ]
        );
    }

    #[test]
    fn only_what_follows_a_change_of_order_is_registered_again() {
        let old = sources(&[0, 1], &[1, 2, 3]);
        assert_eq!(kept(&[], &old), 0);
        assert_eq!(kept(&old, &old), 9);
        assert_eq!(kept(&old, &sources(&[0, 1], &[1, 2, 3, 4])), 5);
        assert_eq!(kept(&old, &sources(&[0, 1], &[1, 3, 2])), 3);
        assert_eq!(kept(&old, &sources(&[0, 1], &[2, 3])), 2);
        assert_eq!(kept(&old, &sources(&[0, 1, 2], &[1, 2, 3])), 2);
        assert_eq!(kept(&old, &sources(&[], &[])), 0);
    }

    #[test]
    fn each_window_gets_a_border_slot_and_only_the_focused_one_is_visible() {
        let wanted = focused(2);
        assert_eq!(
            order_of(&wanted),
            [
                Source::Wallpaper(0),
                Source::Window(1),
                Source::Border(1),
                Source::Window(2),
                Source::Border(2),
                Source::Window(3),
                Source::Border(3),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
            ]
        );
        let visible_borders: Vec<_> = wanted
            .iter()
            .filter(|w| matches!(w.source, Source::Border(_)) && w.visible)
            .map(|w| w.source)
            .collect();
        assert_eq!(visible_borders, [Source::Border(2)]);
        assert_eq!(Source::Border(1).picture_key(), Source::Border(0));
        assert_eq!(Source::Border(2).picture_key(), Source::Border(0));
    }

    #[test]
    fn moving_the_focus_keeps_all_slots_and_toggling_border_reregisters_from_first_window() {
        let plain = sources(&[0], &[1, 2, 3]);
        let hidden_borders = contents(&frame(&[0], &[1, 2, 3]), false, true);
        assert_eq!(kept(&focused(2), &focused(2)), 11);
        assert_eq!(kept(&focused(1), &focused(3)), 11);
        assert_eq!(kept(&focused(3), &focused(2)), 11);
        assert_eq!(kept(&focused(1), &hidden_borders), 11);
        assert!(hidden_borders
            .iter()
            .filter(|w| matches!(w.source, Source::Border(_)))
            .all(|w| !w.visible));
        assert_eq!(kept(&plain, &focused(3)), 2);
        assert_eq!(kept(&focused(1), &plain), 2);
    }

    #[test]
    fn shade_keeps_empty_slots_hidden_and_is_skipped_in_high_contrast() {
        let mut shaded = frame(&[0], &[1, 2]);
        let tabs = [2, 5].map(|window_id| StripTab {
            window_id,
            label: TabLabel {
                title: String::new(),
                icon: None,
            },
        });
        shaded.tab_strips.push(TabStripFrame {
            window_id: 2,
            strip: Arc::new(StripTabs {
                tabs: tabs.into(),
                active: 0,
                height: 28,
                gap: 8,
                colors: TabStripColors::default(),
                scale_factor: 1.0,
            }),
            rect: RECT,
            size: (20, 20),
        });
        shaded.shade = [RECT, Rect::new(0, 0, 0, 5), RECT, RECT];
        shaded.border = Some(BorderFrame {
            window_id: 1,
            rect: RECT,
            size: (20, 20),
            style: StripBorder {
                color_bgr: 0,
                width: 2,
                position: BorderPosition::Inside,
                corner_radius: 8.0,
            },
        });
        let normal = contents(&shaded, false, true);
        assert_eq!(
            order_of(&normal),
            [
                Source::Wallpaper(0),
                Source::Window(1),
                Source::Border(1),
                Source::Window(2),
                Source::Border(2),
                Source::TabStrip(2),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
            ]
        );
        let shade_visibility: Vec<_> = normal
            .iter()
            .filter_map(|w| match w.source {
                Source::Shade(side) => Some((side, w.visible)),
                _ => None,
            })
            .collect();
        assert_eq!(
            shade_visibility,
            [(0, true), (1, false), (2, true), (3, true)]
        );

        assert_eq!(
            order_of(&contents(&shaded, true, true)),
            [
                Source::Wallpaper(0),
                Source::Window(1),
                Source::Border(1),
                Source::Window(2),
                Source::Border(2),
                Source::TabStrip(2),
            ]
        );
    }

    #[test]
    fn kept_slots_preserves_wallpapers_and_windows_with_shade() {
        let shaded_frame = |windows: &[u64], offset_x: i32| {
            let mut f = frame(&[0, 1], windows);
            for w in &mut f.windows {
                w.rect.x += offset_x;
            }
            f.shade = [RECT; 4];
            f.border = Some(BorderFrame {
                window_id: 1,
                rect: RECT,
                size: (20, 20),
                style: StripBorder {
                    color_bgr: 0,
                    width: 2,
                    position: BorderPosition::Inside,
                    corner_radius: 8.0,
                },
            });
            contents(&f, false, true)
        };
        let initial = shaded_frame(&[1, 2], 0);
        // Scroll: all slots kept.
        assert_eq!(kept(&initial, &shaded_frame(&[1, 2], -200)), initial.len());
        // Adding a window at the end: existing wallpapers, windows, and borders kept.
        assert_eq!(kept(&initial, &shaded_frame(&[1, 2, 3], 0)), 6);
    }

    #[test]
    fn shade_uses_an_inner_crop_inside_its_picture() {
        let (w, h) = SHADE_PICTURE_SIZE;
        for side in 0..4 {
            let crop = fixed_crop(Source::Shade(side), RECT).expect("shade crop");
            assert!(crop.x > 0 && crop.y > 0);
            assert!(crop.width > 0 && crop.height > 0);
            assert!(crop.x + crop.width < w);
            assert!(crop.y + crop.height < h);
            assert_eq!(crop, SHADE_CROP);
        }
        assert_eq!(fixed_crop(Source::Wallpaper(0), RECT), Some(RECT));
        assert_eq!(fixed_crop(Source::Border(1), RECT), None);
        assert_eq!(fixed_crop(Source::TabStrip(1), RECT), None);
    }

    #[test]
    fn switching_tabs_registers_only_the_windows_again() {
        let showing = |active: usize| {
            let tabs = [4, 5].map(|window_id| StripTab {
                window_id,
                label: TabLabel {
                    title: String::new(),
                    icon: None,
                },
            });
            let owner = tabs[active].window_id;
            let mut frame = frame(&[0], &[owner, 3]);
            frame.tab_strips.push(TabStripFrame {
                window_id: owner,
                strip: Arc::new(StripTabs {
                    tabs: tabs.into(),
                    active,
                    height: 28,
                    gap: 8,
                    colors: TabStripColors::default(),
                    scale_factor: 1.0,
                }),
                rect: RECT,
                size: (20, 20),
            });
            contents(&frame, false, false)
        };
        assert_eq!(
            order_of(&showing(1)),
            [
                Source::Wallpaper(0),
                Source::Window(5),
                Source::TabStrip(4),
                Source::Window(3),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
            ]
        );
        assert_eq!(kept(&showing(0), &showing(1)), 1);
    }

    #[test]
    fn tab_strip_sits_with_owner_in_front_of_or_behind_float() {
        let order_for = |windows: &[u64]| {
            let tabs = [4, 5].map(|window_id| StripTab {
                window_id,
                label: TabLabel {
                    title: String::new(),
                    icon: None,
                },
            });
            let mut frame = frame(&[0], windows);
            frame.tab_strips.push(TabStripFrame {
                window_id: 4,
                strip: Arc::new(StripTabs {
                    tabs: tabs.into(),
                    active: 0,
                    height: 28,
                    gap: 8,
                    colors: TabStripColors::default(),
                    scale_factor: 1.0,
                }),
                rect: RECT,
                size: (20, 20),
            });
            order_of(&contents(&frame, false, false))
        };
        // Float behind tabbed column: tab strip sits above the float.
        assert_eq!(
            order_for(&[9, 4]),
            [
                Source::Wallpaper(0),
                Source::Window(9),
                Source::Window(4),
                Source::TabStrip(4),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
            ]
        );
        // Float in front of tabbed column: float covers the tab strip.
        assert_eq!(
            order_for(&[4, 9]),
            [
                Source::Wallpaper(0),
                Source::Window(4),
                Source::TabStrip(4),
                Source::Window(9),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
            ]
        );
    }

    #[test]
    fn clearing_a_crop_requests_reregistration() {
        let mut slot = Slot {
            source: Source::Window(1),
            handle: None,
            crop: None,
            visible: false,
        };
        assert!(!apply_crop(&mut slot, None));
        assert!(!apply_crop(&mut slot, Some(RECT)));
        assert!(!apply_crop(&mut slot, Some(Rect::new(1, 2, 3, 4))));
        assert!(apply_crop(&mut slot, None));
        assert_eq!(slot.crop, None);
    }

    #[test]
    fn wallpaper_is_cropped_to_the_work_area() {
        let primary = Rect::new(0, 0, 1920, 1040);
        assert_eq!(wallpaper_crop(primary, (0, 0)), primary);
        // Another monitor lies up and to the left of the primary one.
        assert_eq!(
            wallpaper_crop(primary, (-2560, -200)),
            Rect::new(2560, 200, 1920, 1040)
        );
        assert_eq!(
            wallpaper_crop(Rect::new(-2560, -160, 2560, 1400), (-2560, -200)),
            Rect::new(0, 40, 2560, 1400)
        );
    }

    #[test]
    fn invisible_borders_are_cropped_only_when_the_source_has_them() {
        let insets = (7, 0, 7, 7);
        let crop = |source, high_contrast| window_crop(source, (814, 607), insets, high_contrast);
        assert_eq!(crop((814, 607), false), Some(Rect::new(7, 0, 800, 600)));
        assert_eq!(crop((800, 600), false), None);
        // High contrast paints those borders, and the layout counts them.
        assert_eq!(crop((814, 607), true), Some(Rect::new(0, 0, 814, 607)));
        // Too small to have anything left.
        assert_eq!(window_crop((10, 5), (10, 5), insets, false), None);
    }

    #[test]
    fn workspace_labels_sit_above_shade_and_keep_slots_on_scroll_and_selection() {
        let labeled_frame = |active: usize, offset_x: i32| {
            let mut f = frame(&[0, 4], &[1, 2]);
            for w in &mut f.windows {
                w.rect.x += offset_x;
            }
            f.shade = [RECT; 4];
            f.workspace_labels = [(0, 0), (4, 300)]
                .into_iter()
                .map(|(workspace_index, y)| WorkspaceLabelFrame {
                    workspace_index,
                    label: (workspace_index + 1).to_string(),
                    rect: Rect::new(offset_x, y, 18, 27),
                    font_px: 20,
                    active: active == workspace_index,
                })
                .collect();
            f
        };

        let initial = labeled_frame(0, 0);
        let normal = contents(&initial, false, false);
        assert_eq!(
            order_of(&normal),
            [
                Source::Wallpaper(0),
                Source::Wallpaper(4),
                Source::Window(1),
                Source::Window(2),
                Source::Shade(0),
                Source::Shade(1),
                Source::Shade(2),
                Source::Shade(3),
                Source::WorkspaceLabel(0),
                Source::WorkspaceLabel(4),
            ]
        );
        assert_eq!(
            order_of(&contents(&initial, true, false)),
            [
                Source::Wallpaper(0),
                Source::Wallpaper(4),
                Source::Window(1),
                Source::Window(2),
                Source::WorkspaceLabel(0),
                Source::WorkspaceLabel(4),
            ]
        );
        assert_eq!(
            kept(&normal, &contents(&labeled_frame(4, -200), false, false)),
            normal.len()
        );
        assert_eq!(fixed_crop(Source::WorkspaceLabel(0), RECT), None);
        assert_eq!(fixed_crop(Source::WorkspaceLabel(4), RECT), None);
    }

    #[test]
    fn changing_workspace_label_keeps_slots_and_layer_order() {
        let with_labels = |labels: [(&str, i32); 2]| {
            let mut f = frame(&[0, 4], &[1, 2]);
            f.shade = [RECT; 4];
            f.workspace_labels = [(0, 0, labels[0]), (4, 300, labels[1])]
                .into_iter()
                .map(|(workspace_index, y, (text, width))| WorkspaceLabelFrame {
                    workspace_index,
                    label: text.to_string(),
                    rect: Rect::new(0, y, width, 27),
                    font_px: 20,
                    active: workspace_index == 0,
                })
                .collect();
            f
        };

        let before = contents(&with_labels([("1", 18), ("5", 18)]), false, false);
        let after = contents(
            &with_labels([("1 web", 120), ("5 chat", 140)]),
            false,
            false,
        );
        assert_eq!(kept(&before, &after), before.len());
        assert_eq!(order_of(&before), order_of(&after));
    }

    #[test]
    fn cached_workspace_label_repaints_across_opacity_and_high_contrast_changes() {
        let _ops = crate::window_ops::isolate_current_thread();
        let label_paints = || {
            crate::window_ops::snapshot()
                .sites
                .into_iter()
                .filter(|site| site.site == "overview_strip::label_paint")
                .map(|site| site.counters.raw_api_calls)
                .sum::<u64>()
        };
        let mut thumbnails = Thumbnails::new(0);
        thumbnails.open(Rect::new(0, 0, 200, 100));
        let mut f = frame(&[0], &[1]);
        f.backdrop_bgr = 0x262626;
        f.workspace_labels.push(WorkspaceLabelFrame {
            workspace_index: 0,
            label: "1".to_string(),
            rect: Rect::new(0, 0, 18, 27),
            font_px: 20,
            active: true,
        });

        let start = label_paints();
        f.background_opacity = OPAQUE;
        thumbnails.paint_pictures(&f, false);
        assert_eq!(label_paints(), start + 1);

        // Unchanged opaque frame stays cached.
        thumbnails.paint_pictures(&f, false);
        assert_eq!(label_paints(), start + 1);

        // Switching opaque -> translucent must repaint the cached label with its plate.
        f.background_opacity = 120;
        thumbnails.paint_pictures(&f, false);
        assert_eq!(label_paints(), start + 2);

        // Switching between two translucent opacities with the same backdrop stays cached.
        f.background_opacity = 50;
        thumbnails.paint_pictures(&f, false);
        assert_eq!(label_paints(), start + 2);

        // Switching translucent -> opaque must repaint to drop the plate.
        f.background_opacity = OPAQUE;
        thumbnails.paint_pictures(&f, false);
        assert_eq!(label_paints(), start + 3);

        // Switching translucent -> high contrast drops the plate and repaints.
        f.background_opacity = 120;
        thumbnails.paint_pictures(&f, false);
        assert_eq!(label_paints(), start + 4);
        thumbnails.paint_pictures(&f, true);
        assert_eq!(label_paints(), start + 5);

        thumbnails.clear();
    }

    struct DummyWindow(windows::Win32::Foundation::HWND);

    impl DummyWindow {
        fn new() -> Self {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP,
            };
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    120,
                    80,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("create dummy STATIC window")
            };
            Self(hwnd)
        }

        fn id(&self) -> WindowId {
            self.0 .0 as WindowId
        }
    }

    impl Drop for DummyWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
            }
        }
    }

    fn border_frame(window_id: WindowId, rect: Rect) -> BorderFrame {
        BorderFrame {
            window_id,
            rect,
            size: (20, 20),
            style: StripBorder {
                color_bgr: 0x00FF8000,
                width: 2,
                position: BorderPosition::Inside,
                corner_radius: 8.0,
            },
        }
    }

    fn shaded_frame_with_windows(
        windows: &[WindowId],
        focused_window: WindowId,
        offset_x: i32,
    ) -> Frame {
        let mut f = Frame {
            workspaces: Vec::new(),
            windows: windows
                .iter()
                .enumerate()
                .map(|(idx, &window_id)| WindowFrame {
                    window_id,
                    rect: Rect::new(offset_x + idx as i32 * 40, 20, 30, 30),
                })
                .collect(),
            tab_strips: Vec::new(),
            border: Some(border_frame(
                focused_window,
                Rect::new(offset_x, 20, 30, 30),
            )),
            shade: [
                Rect::new(0, 0, 200, 10),
                Rect::new(0, 90, 200, 10),
                Rect::new(0, 10, 10, 80),
                Rect::new(190, 10, 10, 80),
            ],
            workspace_labels: Vec::new(),
            backdrop_bgr: 0x202020,
            background_opacity: OPAQUE,
            backdrop_rect: Rect::new(0, 0, 200, 100),
        };
        if let Some(pos) = windows.iter().position(|&id| id == focused_window) {
            f.border.as_mut().unwrap().rect = f.windows[pos].rect;
        }
        f
    }

    fn slot_handles(thumbnails: &Thumbnails) -> HashMap<Source, isize> {
        thumbnails
            .slots
            .iter()
            .filter_map(|slot| slot.handle.as_ref().map(|h| (slot.source, h.as_isize())))
            .collect()
    }

    #[test]
    fn focus_move_does_not_reregister_or_update_hidden_borders() {
        use crate::window_ops::{self, DwmThumbnailOp};

        let _ops = window_ops::isolate_current_thread();
        let overlay = DummyWindow::new();
        let win_a = DummyWindow::new();
        let win_b = DummyWindow::new();
        let win_c = DummyWindow::new();
        let windows = [win_a.id(), win_b.id(), win_c.id()];

        let mut thumbnails = Thumbnails::new(overlay.0 .0 as isize);
        thumbnails.open(Rect::new(0, 0, 200, 100));

        let mut vsyncs = 0usize;
        thumbnails.draw(
            &shaded_frame_with_windows(&windows, win_a.id(), 10),
            false,
            || {
                vsyncs += 1;
            },
        );
        assert_eq!(
            vsyncs, 0,
            "show (on_screen == false) must not wait for extra vsync"
        );

        let handles = slot_handles(&thumbnails);
        let border_a = handles[&Source::Border(win_a.id())];
        let border_b = handles[&Source::Border(win_b.id())];
        let border_c = handles[&Source::Border(win_c.id())];
        assert!(handles.contains_key(&Source::Shade(0)));
        assert!(handles.contains_key(&Source::Shade(3)));

        // Move focus within the same set of windows (A -> B).
        let before = window_ops::dwm_thumbnail_ops_log().len();
        thumbnails.draw(
            &shaded_frame_with_windows(&windows, win_b.id(), 10),
            true,
            || {
                vsyncs += 1;
            },
        );
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(vsyncs, 0, "focus move must not wait for extra vsync");
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
            )),
            "focus move A->B must not register or unregister thumbnails: {delta:?}"
        );
        assert!(
            delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: false } if *handle == border_a
            )),
            "previous border A must be hidden"
        );
        assert!(
            delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: true } if *handle == border_b
            )),
            "new border B must be shown"
        );
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, .. } if *handle == border_c
            )),
            "unrelated hidden border C must not be updated"
        );

        // Move focus to another window representing a different workspace (B -> C).
        let before = window_ops::dwm_thumbnail_ops_log().len();
        let mut cross_ws = shaded_frame_with_windows(&windows, win_c.id(), 10);
        cross_ws.windows[2].rect.y = 140;
        cross_ws.border.as_mut().unwrap().rect = cross_ws.windows[2].rect;
        thumbnails.draw(&cross_ws, true, || {
            vsyncs += 1;
        });
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(
            vsyncs, 0,
            "cross-workspace focus move must not wait for extra vsync"
        );
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
            )),
            "focus move B->C must not register or unregister thumbnails: {delta:?}"
        );
        assert!(delta.iter().any(|op| matches!(
            op,
            DwmThumbnailOp::Update { handle, visible: false } if *handle == border_b
        )));
        assert!(delta.iter().any(|op| matches!(
            op,
            DwmThumbnailOp::Update { handle, visible: true } if *handle == border_c
        )));
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, .. } if *handle == border_a
            )),
            "already-hidden border A must not be updated"
        );

        // Subsequent animation frame updates moving content, not hidden borders.
        let before = window_ops::dwm_thumbnail_ops_log().len();
        let mut anim = cross_ws.clone();
        for w in &mut anim.windows {
            w.rect.x -= 5;
        }
        anim.border.as_mut().unwrap().rect = anim.windows[2].rect;
        thumbnails.draw(&anim, true, || {
            vsyncs += 1;
        });
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(
            vsyncs, 0,
            "normal animation frame must not wait for extra vsync"
        );
        assert!(delta.iter().all(|op| !matches!(
            op,
            DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
        )));
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, .. } if *handle == border_a || *handle == border_b
            )),
            "animation frame must skip already-hidden border slots: {delta:?}"
        );
        assert!(delta.iter().any(|op| matches!(
            op,
            DwmThumbnailOp::Update { handle, visible: true } if *handle == border_c
        )));

        thumbnails.clear();
    }

    #[test]
    fn clearing_border_temporarily_keeps_border_slots_without_reregistration() {
        use crate::window_ops::{self, DwmThumbnailOp};

        let _ops = window_ops::isolate_current_thread();
        let overlay = DummyWindow::new();
        let win_a = DummyWindow::new();
        let win_b = DummyWindow::new();
        let windows = [win_a.id(), win_b.id()];

        let mut thumbnails = Thumbnails::new(overlay.0 .0 as isize);
        thumbnails.open(Rect::new(0, 0, 200, 100));

        let mut vsyncs = 0usize;
        thumbnails.draw(
            &shaded_frame_with_windows(&windows, win_a.id(), 10),
            false,
            || vsyncs += 1,
        );
        assert_eq!(vsyncs, 0);

        let handles = slot_handles(&thumbnails);
        let border_a = handles[&Source::Border(win_a.id())];
        let border_b = handles[&Source::Border(win_b.id())];

        // Move focus to an empty workspace / borderless window (border = None).
        let before = window_ops::dwm_thumbnail_ops_log().len();
        let mut borderless = shaded_frame_with_windows(&windows, win_a.id(), 10);
        borderless.border = None;
        thumbnails.draw(&borderless, true, || vsyncs += 1);
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(vsyncs, 0, "clearing border must not wait for extra vsync");
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
            )),
            "clearing border must not register or unregister thumbnails: {delta:?}"
        );
        assert!(
            delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: false } if *handle == border_a
            )),
            "previous border A must be hidden when border becomes None"
        );
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, .. } if *handle == border_b
            )),
            "already-hidden border B must not be updated"
        );

        // Move focus back to bordered window B.
        let before = window_ops::dwm_thumbnail_ops_log().len();
        thumbnails.draw(
            &shaded_frame_with_windows(&windows, win_b.id(), 10),
            true,
            || vsyncs += 1,
        );
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(vsyncs, 0, "restoring border must not wait for extra vsync");
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
            )),
            "restoring border must not register or unregister thumbnails: {delta:?}"
        );
        assert!(
            delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: true } if *handle == border_b
            )),
            "new border B must be shown"
        );
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, .. } if *handle == border_a
            )),
            "already-hidden border A must not be updated"
        );

        thumbnails.clear();
    }

    #[test]
    fn open_and_close_shade_transitions_do_not_reregister_with_labels() {
        use crate::window_ops::{self, DwmThumbnailOp};

        let _ops = window_ops::isolate_current_thread();
        let overlay = DummyWindow::new();
        let win_a = DummyWindow::new();
        let windows = [win_a.id()];

        let mut thumbnails = Thumbnails::new(overlay.0 .0 as isize);
        thumbnails.open(Rect::new(0, 0, 200, 100));

        let mut empty_shade = shaded_frame_with_windows(&windows, win_a.id(), 10);
        empty_shade.shade = [Rect::new(0, 0, 0, 0); 4];
        empty_shade.workspace_labels.push(WorkspaceLabelFrame {
            workspace_index: 0,
            label: "1".to_string(),
            rect: Rect::new(10, 0, 18, 20),
            font_px: 14,
            active: true,
        });

        let mut vsyncs = 0usize;
        thumbnails.draw(&empty_shade, false, || vsyncs += 1);
        assert_eq!(vsyncs, 0);

        let handles = slot_handles(&thumbnails);
        for side in 0..4 {
            assert!(
                handles.contains_key(&Source::Shade(side)),
                "shade slot {side} must be registered even when initially empty"
            );
        }
        assert!(handles.contains_key(&Source::WorkspaceLabel(0)));

        // Open zoom introduces non-empty shade rects in front of the label.
        let before = window_ops::dwm_thumbnail_ops_log().len();
        let mut with_shade = empty_shade.clone();
        with_shade.shade = [
            Rect::new(0, 0, 200, 10),
            Rect::new(0, 90, 200, 10),
            Rect::new(0, 10, 10, 80),
            Rect::new(190, 10, 10, 80),
        ];
        thumbnails.draw(&with_shade, true, || vsyncs += 1);
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(vsyncs, 0, "shade appearing must not wait for extra vsync");
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
            )),
            "shade appearing must not register or unregister thumbnails: {delta:?}"
        );
        for side in 0..4 {
            let shade_h = handles[&Source::Shade(side)];
            assert!(delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: true } if *handle == shade_h
            )));
        }

        // Close zoom shrinks all shade rects back to empty.
        let before = window_ops::dwm_thumbnail_ops_log().len();
        thumbnails.draw(&empty_shade, true, || vsyncs += 1);
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        assert_eq!(vsyncs, 0, "shade shrinking must not wait for extra vsync");
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Register | DwmThumbnailOp::Unregister { .. }
            )),
            "shade shrinking must not register or unregister thumbnails: {delta:?}"
        );
        for side in 0..4 {
            let shade_h = handles[&Source::Shade(side)];
            assert!(delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: false } if *handle == shade_h
            )));
        }

        thumbnails.clear();
    }

    #[test]
    fn reregistration_stages_invisible_waits_vsync_and_hands_over_tightly() {
        use crate::window_ops::{self, DwmThumbnailOp};

        let _ops = window_ops::isolate_current_thread();
        let overlay = DummyWindow::new();
        let win_a = DummyWindow::new();
        let win_b = DummyWindow::new();
        let win_c = DummyWindow::new();
        let initial_order = [win_a.id(), win_b.id()];

        let mut thumbnails = Thumbnails::new(overlay.0 .0 as isize);
        thumbnails.open(Rect::new(0, 0, 200, 100));

        let mut vsyncs = 0usize;
        thumbnails.draw(
            &shaded_frame_with_windows(&initial_order, win_a.id(), 10),
            false,
            || vsyncs += 1,
        );
        assert_eq!(
            vsyncs, 0,
            "initial show setup must not wait for extra vsync"
        );

        let old_handles = slot_handles(&thumbnails);
        assert_eq!(old_handles.len(), 2 * 2 + 4); // 2 windows, 2 borders, 4 shades

        // Prepend win_c so every existing window, border, and shade side is reregistered.
        let new_order = [win_c.id(), win_a.id(), win_b.id()];
        let before = window_ops::dwm_thumbnail_ops_log().len();
        let mut vsync_at = None;
        thumbnails.draw(
            &shaded_frame_with_windows(&new_order, win_b.id(), 10),
            true,
            || {
                vsyncs += 1;
                vsync_at = Some(window_ops::dwm_thumbnail_ops_log().len() - before);
            },
        );
        let delta = &window_ops::dwm_thumbnail_ops_log()[before..];
        let new_handles = slot_handles(&thumbnails);

        assert_eq!(
            vsyncs, 1,
            "on-screen reregistration must wait for exactly one extra vsync"
        );
        let vsync_idx = vsync_at.expect("vsync callback must have fired");

        // All replacement registrations must happen before the vsync and before
        // any thumbnail update or unregistration.
        let first_non_register = delta
            .iter()
            .position(|op| !matches!(op, DwmThumbnailOp::Register))
            .expect("expected updates/unregisters after registers");
        assert!(
            delta[..first_non_register]
                .iter()
                .all(|op| matches!(op, DwmThumbnailOp::Register)),
            "all registrations must finish first"
        );
        assert!(
            !delta[first_non_register..]
                .iter()
                .any(|op| matches!(op, DwmThumbnailOp::Register)),
            "no registration may happen after handover begins: {delta:?}"
        );
        assert_eq!(
            vsync_idx, first_non_register,
            "extra vsync must occur after all registrations and before handover updates"
        );

        // Every replaced shade side must show new and immediately hide old in adjacent calls.
        for side in 0..4 {
            let source = Source::Shade(side);
            let old_h = old_handles[&source];
            let new_h = new_handles[&source];
            assert_ne!(old_h, new_h, "shade {side} should have been replaced");
            let show_new = delta
                .iter()
                .position(|op| {
                    matches!(
                        op,
                        DwmThumbnailOp::Update { handle, visible: true } if *handle == new_h
                    )
                })
                .expect("new shade must be shown");
            let hide_old = delta
                .iter()
                .position(|op| {
                    matches!(
                        op,
                        DwmThumbnailOp::Update { handle, visible: false } if *handle == old_h
                    )
                })
                .expect("old shade must be hidden");
            assert_eq!(
                hide_old,
                show_new + 1,
                "shade {side}: old handle must be hidden immediately after new handle is shown"
            );
            let unreg_old = delta
                .iter()
                .position(
                    |op| matches!(op, DwmThumbnailOp::Unregister { handle } if *handle == old_h),
                )
                .expect("old shade must be unregistered");
            assert!(hide_old < unreg_old);
        }

        // Every replaced window must show its new handle before hiding or unregistering the old one.
        for win_id in initial_order {
            let source = Source::Window(win_id);
            let old_h = old_handles[&source];
            let new_h = new_handles[&source];
            assert_ne!(old_h, new_h, "window {win_id} should have been replaced");
            let show_new = delta
                .iter()
                .position(|op| {
                    matches!(
                        op,
                        DwmThumbnailOp::Update { handle, visible: true } if *handle == new_h
                    )
                })
                .expect("new window thumbnail must be shown");
            let hide_old = delta.iter().position(|op| {
                matches!(
                    op,
                    DwmThumbnailOp::Update { handle, visible: false } if *handle == old_h
                )
            });
            let unreg_old = delta
                .iter()
                .position(
                    |op| matches!(op, DwmThumbnailOp::Unregister { handle } if *handle == old_h),
                )
                .expect("old window thumbnail must be unregistered");
            if let Some(hide_old) = hide_old {
                assert!(
                    show_new < hide_old,
                    "window {win_id}: hole before hiding old"
                );
                assert!(hide_old < unreg_old);
            }
            assert!(
                show_new < unreg_old,
                "window {win_id}: hole before unregistering old"
            );
        }

        // Old focused border (win_a) is now unfocused in its replacement slot:
        // replacement must stay hidden while old border is hidden before unregister.
        let old_border_a = old_handles[&Source::Border(win_a.id())];
        let new_border_a = new_handles[&Source::Border(win_a.id())];
        assert!(
            !delta.iter().any(|op| matches!(
                op,
                DwmThumbnailOp::Update { handle, visible: true } if *handle == new_border_a
            )),
            "unfocused replacement border must not be shown"
        );
        let hide_old_border_a = delta
            .iter()
            .position(|op| {
                matches!(
                    op,
                    DwmThumbnailOp::Update { handle, visible: false } if *handle == old_border_a
                )
            })
            .expect("old visible border A must be hidden during handover");
        let unreg_old_border_a = delta
            .iter()
            .position(
                |op| matches!(op, DwmThumbnailOp::Unregister { handle } if *handle == old_border_a),
            )
            .expect("old border A must be unregistered");
        assert!(hide_old_border_a < unreg_old_border_a);

        thumbnails.clear();
    }
}
