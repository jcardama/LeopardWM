//! The DWM thumbnails the strip is made of.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use leopardwm_core_layout::{Rect, WindowId};
use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;

use super::camera::Frame;
use super::picture::{Picture, Subject};
use super::StripTabs;
use crate::placement::frame_rect_to_visible_rect;
use crate::thumbnail::{self, ThumbnailHandle};

pub(super) const OPAQUE: u8 = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    /// The desktop behind the workspace with this index.
    Wallpaper(usize),
    Window(WindowId),
    /// The focus border.
    Border,
    /// The tab strip whose first tab stands for this window.
    TabStrip(WindowId),
}

impl Source {
    /// Whether it is shown through a [`Picture`].
    fn is_picture(self) -> bool {
        matches!(self, Self::Border | Self::TabStrip(_))
    }
}

struct Slot {
    source: Source,
    /// `None` when DWM refused it; the slot still holds its place in the order.
    handle: Option<ThumbnailHandle>,
    crop: Option<Rect>,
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
    /// Sources that failed since the overlay opened. They are not tried again,
    /// which also keeps the log to one warning each.
    failed: HashSet<Source>,
    /// Pictures the open overlay has needed so far, `None` for those whose
    /// window could not be created.
    pictures: HashMap<Source, Option<Picture>>,
}

impl Thumbnails {
    pub(super) fn new(overlay: isize) -> Self {
        Self {
            overlay,
            desktop: 0,
            work_area: Rect::new(0, 0, 0, 0),
            wallpaper_crop: Rect::new(0, 0, 0, 0),
            slots: Vec::new(),
            failed: HashSet::new(),
            pictures: HashMap::new(),
        }
    }

    /// Get ready to show `work_area` (screen coordinates).
    pub(super) fn open(&mut self, work_area: Rect) {
        self.desktop = unsafe { GetShellWindow() }.0 as WindowId;
        self.work_area = work_area;
        self.wallpaper_crop = wallpaper_crop(work_area, thumbnail::virtual_screen_origin());
        self.failed.clear();
        self.slots.retain(|slot| slot.handle.is_some());
        self.measure();
    }

    /// Unregister everything. The overlay must be hidden by now, or DWM
    /// composites it once more with only its backdrop.
    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.pictures.clear();
    }

    /// Read the crops again, as windows may have been resized or restyled.
    pub(super) fn measure(&mut self) {
        let high_contrast = crate::is_high_contrast_enabled();
        for slot in &mut self.slots {
            slot.crop = match slot.source {
                Source::Wallpaper(_) => Some(self.wallpaper_crop),
                Source::Window(window_id) => slot
                    .handle
                    .as_ref()
                    .and_then(|handle| measure_window(handle, window_id, high_contrast)),
                Source::Border | Source::TabStrip(_) => None,
            };
        }
    }

    /// Put everything where `frame` has it, registering what is missing.
    pub(super) fn draw(&mut self, frame: &Frame) {
        let mut wanted = contents(frame);
        self.paint_pictures(frame);
        wanted.retain(|(source, _)| {
            !source.is_picture() || self.pictures.get(source).is_some_and(Option::is_some)
        });
        let kept = kept_slots(self.slots.iter().map(|slot| slot.source), &wanted);
        // Unregistered only once the replacements are in place, so that DWM
        // cannot composite a frame with holes.
        let replaced = self.slots.split_off(kept);
        if kept < wanted.len() {
            for &(source, _) in &wanted[kept..] {
                let handle = self.register(source);
                self.slots.push(Slot {
                    source,
                    handle,
                    crop: None,
                });
            }
            self.measure();
        }
        for (slot, (_, rect)) in self.slots.iter_mut().zip(wanted) {
            let Some(handle) = &slot.handle else {
                continue;
            };
            // DWM rejects empty rects, which small windows can shrink to.
            let rect = Rect::new(rect.x, rect.y, rect.width.max(1), rect.height.max(1));
            let picture = self.pictures.get(&slot.source).and_then(Option::as_ref);
            let opacity = picture.map_or(OPAQUE, Picture::opacity);
            let updated =
                thumbnail::update_cropped(handle.as_isize(), rect, slot.crop, opacity, true);
            if let Err(error) = updated {
                tracing::warn!(
                    "overview thumbnail update({:?}) failed: {error}",
                    slot.source
                );
                self.failed.insert(slot.source);
                slot.handle = None;
            }
        }
        drop(replaced);
    }

    /// Have everything ready that `frame` shows through a picture.
    fn paint_pictures(&mut self, frame: &Frame) {
        if let Some(border) = frame.border {
            self.paint(Source::Border, border.size, Subject::Border(border.style));
        }
        for tab_strip in &frame.tab_strips {
            let subject = Subject::TabStrip(Arc::clone(&tab_strip.strip));
            self.paint(tab_strip_source(&tab_strip.strip), tab_strip.size, subject);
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
            Source::Wallpaper(_) => self.desktop,
            Source::Window(window_id) => window_id,
            Source::Border | Source::TabStrip(_) => {
                self.pictures.get(&source)?.as_ref()?.window_id()
            }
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

/// What `frame` shows, back to front. The border lies directly above its
/// window, as on the desktop, so windows drawn later cover it.
fn contents(frame: &Frame) -> Vec<(Source, Rect)> {
    let wallpapers = frame
        .workspaces
        .iter()
        .map(|workspace| (Source::Wallpaper(workspace.workspace_index), workspace.rect));
    let tab_strips = frame
        .tab_strips
        .iter()
        .map(|tab_strip| (tab_strip_source(&tab_strip.strip), tab_strip.rect));
    let windows = frame.windows.iter().flat_map(|window| {
        let border = frame
            .border
            .filter(|border| border.window_id == window.window_id)
            .map(|border| (Source::Border, border.rect));
        std::iter::once((Source::Window(window.window_id), window.rect)).chain(border)
    });
    wallpapers.chain(tab_strips).chain(windows).collect()
}

/// How many registered sources can stay. From the first difference on, all
/// have to be registered again to end up in the wanted order.
fn kept_slots(registered: impl Iterator<Item = Source>, wanted: &[(Source, Rect)]) -> usize {
    registered
        .zip(wanted)
        .take_while(|(registered, (wanted, _))| registered == wanted)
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
    use super::super::camera::{BorderFrame, TabStripFrame, WindowFrame, WorkspaceFrame};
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

    fn sources(workspaces: &[usize], windows: &[u64]) -> Vec<(Source, Rect)> {
        contents(&frame(workspaces, windows))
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
        }
    }

    fn focused(window_id: u64) -> Vec<(Source, Rect)> {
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
        contents(&frame)
    }

    fn kept(old: &[(Source, Rect)], new: &[(Source, Rect)]) -> usize {
        kept_slots(old.iter().map(|&(source, _)| source), new)
    }

    #[test]
    fn wallpapers_lie_behind_all_windows() {
        let order: Vec<_> = sources(&[0, 2], &[7, 5]).into_iter().map(|s| s.0).collect();
        assert_eq!(
            order,
            [
                Source::Wallpaper(0),
                Source::Wallpaper(2),
                Source::Window(7),
                Source::Window(5),
            ]
        );
    }

    #[test]
    fn only_what_follows_a_change_of_order_is_registered_again() {
        let old = sources(&[0, 1], &[1, 2, 3]);
        assert_eq!(kept(&[], &old), 0);
        assert_eq!(kept(&old, &old), 5);
        assert_eq!(kept(&old, &sources(&[0, 1], &[1, 2, 3, 4])), 5);
        assert_eq!(kept(&old, &sources(&[0, 1], &[1, 3, 2])), 3);
        assert_eq!(kept(&old, &sources(&[0, 1], &[2, 3])), 2);
        assert_eq!(kept(&old, &sources(&[0, 1, 2], &[1, 2, 3])), 2);
        assert_eq!(kept(&old, &sources(&[], &[])), 0);
    }

    #[test]
    fn border_lies_directly_above_the_focused_window() {
        let order: Vec<_> = focused(2).into_iter().map(|s| s.0).collect();
        let mut expected = vec![Source::Wallpaper(0), Source::Window(1), Source::Window(2)];
        expected.extend([Source::Border, Source::Window(3)]);
        assert_eq!(order, expected);
    }

    #[test]
    fn moving_the_focus_registers_again_only_from_the_first_difference() {
        let plain = sources(&[0], &[1, 2, 3]);
        assert_eq!(kept(&focused(2), &focused(2)), 5);
        assert_eq!(kept(&focused(1), &focused(3)), 2);
        assert_eq!(kept(&focused(3), &focused(2)), 3);
        assert_eq!(kept(&plain, &focused(3)), 4);
        assert_eq!(kept(&focused(1), &plain), 2);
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
            let mut frame = frame(&[0], &[tabs[active].window_id, 3]);
            frame.tab_strips.push(TabStripFrame {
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
            contents(&frame)
        };
        let order: Vec<_> = showing(1).into_iter().map(|s| s.0).collect();
        let mut expected = vec![Source::Wallpaper(0), Source::TabStrip(4)];
        expected.extend([Source::Window(5), Source::Window(3)]);
        assert_eq!(order, expected);
        assert_eq!(kept(&showing(0), &showing(1)), 2);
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
}
