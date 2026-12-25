//! Measures the browser pane's drawing path in a real window: JPEGs decoded
//! off the UI thread, only the newest drawn, each replaced picture released.
//!
//! `browser_frames FOLDER [frames] [fps]` plays the folder's `.jpg` files in
//! name order and prints decode, draw and frame times, and this process's
//! memory over the run.
use gpui::{
    App, AppContext, Application, Bounds, Context, Corners, IntoElement, ParentElement, Render,
    RenderImage, Styled, Window, WindowBounds, WindowOptions, canvas, div, px, size,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use wks_native::browser::frame::decode_jpeg;

type Shared = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

struct Player {
    image: Option<Arc<RenderImage>>,
    paints: Vec<f64>,
    drawn: Vec<Instant>,
}

fn resident_mb() -> f64 {
    let pages = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok());
    pages.unwrap_or_default() * 4096. / 1e6
}

fn report(name: &str, mut values: Vec<f64>) {
    if values.is_empty() {
        return println!("{name}: none");
    }
    values.sort_by(f64::total_cmp);
    let at = |share: f64| values[((values.len() - 1) as f64 * share) as usize];
    println!(
        "{name}: mean {:.2}  p50 {:.2}  p95 {:.2}  max {:.2}  (n={})",
        values.iter().sum::<f64>() / values.len() as f64,
        at(0.5),
        at(0.95),
        at(1.),
        values.len()
    );
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let image = self.image.clone();
        let this = cx.entity().downgrade();
        div().size_full().child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let Some(image) = image else { return };
                    let started = Instant::now();
                    let _ = window.paint_image(bounds, Corners::default(), image, 0, false);
                    let took = started.elapsed().as_secs_f64() * 1e3;
                    let _ = this.update(cx, |this, _| {
                        this.paints.push(took);
                        this.drawn.push(started);
                    });
                },
            )
            .size_full(),
        )
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let folder = args.next().expect("a folder of .jpg files");
    let frames: usize = args.next().map_or(600, |v| v.parse().unwrap());
    let fps: f64 = args.next().map_or(60., |v| v.parse().unwrap());
    let mut files: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "jpg"))
        .collect();
    files.sort();
    let jpegs: Vec<Vec<u8>> = files.iter().map(|f| std::fs::read(f).unwrap()).collect();
    let (width, height, _) = decode_jpeg(&jpegs[0]).unwrap();
    println!(
        "{} files, {width}x{height}, {} KB each",
        jpegs.len(),
        jpegs.iter().map(Vec::len).sum::<usize>() / jpegs.len() / 1024
    );
    Application::new().run(move |cx: &mut App| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(width as f32), px(height as f32)),
                cx,
            ))),
            ..Default::default()
        };
        let window = cx
            .open_window(options, |_, cx| {
                cx.new(|_| Player {
                    image: None,
                    paints: Vec::new(),
                    drawn: Vec::new(),
                })
            })
            .unwrap();
        let newest: Shared = Default::default();
        let (wake, woken) = async_channel::bounded::<()>(1);
        let decodes = Arc::new(Mutex::new(Vec::new()));
        // The hub's place: a frame every 1/fps, decoded, the newest kept.
        std::thread::spawn({
            let (newest, decodes) = (newest.clone(), decodes.clone());
            move || {
                std::thread::sleep(Duration::from_millis(500));
                let started = Instant::now();
                for n in 0..frames {
                    let due = started + Duration::from_secs_f64(n as f64 / fps);
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    let begun = Instant::now();
                    let picture = decode_jpeg(&jpegs[n % jpegs.len()]).unwrap();
                    decodes
                        .lock()
                        .unwrap()
                        .push(begun.elapsed().as_secs_f64() * 1e3);
                    *newest.lock().unwrap() = Some(picture);
                    let _ = wake.try_send(());
                }
            }
        });
        cx.spawn(async move |cx| {
            let mut memory = Vec::new();
            while woken.recv().await.is_ok() {
                let Some((width, height, bgra)) = newest.lock().unwrap().take() else {
                    continue;
                };
                let pixels = image::RgbaImage::from_raw(width, height, bgra).unwrap();
                let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
                let count = window
                    .update(cx, |this, _, cx| {
                        if let Some(old) = this.image.replace(image) {
                            cx.retire_image(old);
                        }
                        cx.notify();
                        this.paints.len()
                    })
                    .unwrap();
                if count.is_multiple_of(60) {
                    memory.push(resident_mb());
                }
            }
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = window.update(cx, |this, _, _| {
                report("decode ms", std::mem::take(&mut decodes.lock().unwrap()));
                report("paint_image ms (copy to upload)", this.paints.clone());
                let gaps = this
                    .drawn
                    .windows(2)
                    .map(|w| (w[1] - w[0]).as_secs_f64() * 1e3);
                report("between drawn frames ms", gaps.collect());
                println!("drawn {} of {frames}", this.drawn.len());
                println!("resident MB over the run: {memory:.0?}");
            });
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
}
