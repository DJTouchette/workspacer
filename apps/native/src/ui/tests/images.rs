//! Pictures that are no longer shown give their memory back.
use super::*;
use gpui::{AnyWindowHandle, Image, StyleRefinement};

const MB: usize = 1024 * 1024;

/// A distinct picture of 1024 by 1024: 4 MB decoded.
fn picture(n: u8) -> Arc<Image> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(1024, 1024, image::Rgba([n, 40, 90, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    Arc::new(Image::from_bytes(gpui::ImageFormat::Png, png.into_inner()))
}

/// A window of pictures, and one more in a view that is drawn from cache.
struct Gallery {
    shown: Vec<Arc<Image>>,
    cached: Option<Entity<Gallery>>,
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .children(self.shown.iter().map(|image| {
                gpui::img(image.clone())
                    .debug_selector(|| "picture".into())
                    .w(px(50.))
            }))
            .children(self.cached.clone().map(|view| {
                gpui::AnyView::from(view).cached(StyleRefinement::default().w(px(60.)).h(px(60.)))
            }))
    }
}

/// The test window has no frames of its own to show a picture that finished
/// decoding on.
fn draw_decoded(gallery: &Entity<Gallery>, cx: &mut TestAppContext) {
    cx.run_until_parked();
    gallery.update(cx, |this, cx| {
        if let Some(cached) = &this.cached {
            cached.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    });
    cx.run_until_parked();
}

fn gallery(
    cx: &mut TestAppContext,
    shown: Vec<Arc<Image>>,
    cached: Option<Arc<Image>>,
) -> (Entity<Gallery>, AnyWindowHandle) {
    let window = cx.add_window(|_, cx| Gallery {
        shown,
        cached: cached.map(|image| {
            cx.new(|_| Gallery {
                shown: vec![image],
                cached: None,
            })
        }),
    });
    let gallery = window.root(cx).unwrap();
    draw_decoded(&gallery, cx);
    (gallery, window.into())
}

fn tiles(window: AnyWindowHandle, cx: &mut TestAppContext) -> usize {
    window
        .update(cx, |_, window, _| window.image_tiles())
        .unwrap()
}

fn show(gallery: &Entity<Gallery>, images: Vec<Arc<Image>>, cx: &mut TestAppContext) {
    gallery.update(cx, |this, cx| {
        this.shown = images;
        cx.notify();
    });
    cx.run_until_parked();
    // Again, for one that finished decoding; the cached view is not rendered.
    gallery.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

#[gpui::test]
fn pictures_seen_before_do_not_pile_up(cx: &mut TestAppContext) {
    let (main, window) = gallery(cx, vec![], None);
    for n in 0..12 {
        show(&main, vec![picture(n)], cx);
        assert!(tiles(window, cx) >= 1, "picture {n} is drawn");
    }
    show(&main, vec![], cx);
    let (held, bytes) = cx.read(|cx| cx.decoded_images());
    assert!(bytes <= 16 * MB, "{held} pictures, {} MB", bytes / MB);
    assert!(held >= 2, "the last ones are kept to be shown again");
    assert_eq!(tiles(window, cx), held, "their tiles went with them");
}

/// The least recently shown goes first, and more pictures than the budget
/// holds all stay while they show.
#[gpui::test]
fn pictures_on_screen_are_never_released(cx: &mut TestAppContext) {
    let (main, window) = gallery(cx, vec![], None);
    let many: Vec<_> = (0..8).map(picture).collect();
    show(&main, many.clone(), cx);
    for _ in 0..3 {
        show(&main, many.clone(), cx);
        assert_eq!(cx.read(|cx| cx.decoded_images()), (8, 32 * MB));
        assert_eq!(tiles(window, cx), 8);
    }
    show(&main, many[..1].to_vec(), cx);
    assert_eq!(cx.read(|cx| cx.decoded_images()), (4, 16 * MB));
    assert_eq!(tiles(window, cx), 4);
}

/// A second window, and a view that is painted again without being rendered,
/// keep what they show while the main window goes through other pictures.
#[gpui::test]
fn another_window_or_a_cached_view_keeps_its_picture(cx: &mut TestAppContext) {
    let (_popout, popout) = gallery(cx, vec![picture(100)], None);
    let (main, window) = gallery(cx, vec![], Some(picture(101)));
    for n in 0..12 {
        show(&main, vec![picture(n)], cx);
        assert_eq!(tiles(popout, cx), 1, "after picture {n}");
        assert!(tiles(window, cx) >= 2, "after picture {n}");
    }
    show(&main, vec![], cx);
    // The two in use, and the last two others.
    assert_eq!(cx.read(|cx| cx.decoded_images()), (4, 16 * MB));
    assert_eq!(tiles(window, cx), 3);
    // A closed window holds nothing.
    popout
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    show(&main, (20..23).map(picture).collect(), cx);
    assert_eq!(cx.read(|cx| cx.decoded_images()), (4, 16 * MB));
}

/// Shown again after it was released, a picture is decoded again, and takes
/// its old room from the first frame: nothing around it moves twice.
#[gpui::test]
fn a_released_picture_keeps_its_room(cx: &mut TestAppContext) {
    let (main, window) = gallery(cx, vec![picture(0)], None);
    let mut visual = VisualTestContext::from_window(window, cx);
    let whole = visual.debug_bounds("picture").unwrap();
    assert_eq!(whole.size, size(px(50.), px(50.)));
    for n in 1..8 {
        show(&main, vec![picture(n)], cx);
    }
    show(&main, vec![], cx);
    main.update(cx, |this, cx| {
        this.shown = vec![picture(0)];
        cx.notify();
    });
    // Drawn once, with nothing decoded yet.
    assert_eq!(visual.debug_bounds("picture").unwrap(), whole);
    cx.run_until_parked();
    assert_eq!(visual.debug_bounds("picture").unwrap(), whole);
}
