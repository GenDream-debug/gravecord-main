//! Click the rendered upload card.
use super::{Pending, Root};
use crate::net::request_channel;
use gpui::{
    Entity, Image, ImageFormat, IntoElement, Render, TestAppContext, Window, div, point,
    prelude::*, px,
};
use std::sync::Arc;

struct Host(Entity<Root>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let card = self.0.update(cx, |root, cx| {
            let pending = root.pending_files.remove(0);
            let card = root.upload_card(0, &pending, cx);
            root.pending_files.insert(0, pending);
            card
        });
        div().size_full().flex().p(px(40.)).child(card)
    }
}

fn window_test(test: fn(&mut TestAppContext)) {
    std::thread::Builder::new()
        .stack_size(128 << 20)
        .spawn(move || {
            let mut app = TestAppContext::single();
            test(&mut app);
            app.run_until_parked();
            app.update(|cx| cx.quit());
            app.run_until_parked();
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_action_bar_does_not_open_the_picture_under_it() {
    window_test(|app| {
        let (requests, _queue) = request_channel();
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let root = app.new(|cx| Root::new(requests, updates, cx));
        root.update(app, |root, _| {
            root.pending_files.push(Pending {
                path: "cat.png".into(),
                name: "cat.png".into(),
                kind: "image",
                preview: Some(Arc::new(Image::from_bytes(ImageFormat::Png, vec![]))),
                picture: Some((400, 400)),
                blurred: None,
                description: None,
                anonymise: None,
            });
        });
        let shown = root.clone();
        let (_, cx) = app.add_window_view(|_, cx| {
            cx.observe(&shown, |_, _, cx| cx.notify()).detach();
            Host(shown)
        });
        cx.run_until_parked();

        let spoiler = cx
            .debug_bounds("upload-spoiler-0")
            .expect("no spoiler button");
        cx.simulate_click(spoiler.center(), Default::default());
        cx.run_until_parked();
        root.read_with(cx, |root, _| {
            assert_eq!(root.pending_files[0].name, "SPOILER_cat.png");
            assert!(root.lightbox.is_none(), "the picture opened as well");
        });

        // The picture itself still opens.
        cx.simulate_click(
            spoiler.center() + point(px(-60.), px(90.)),
            Default::default(),
        );
        cx.run_until_parked();
        root.read_with(cx, |root, _| assert!(root.lightbox.is_some()));
    });
}
