//! Clicks on unlocked overlay widgets, titles, toolbar, and background, plus locked click-through.
use super::Root;
use crate::net::request_channel;
use dc_overlay::menus::Menu;
use dc_overlay::zones;
use gpui::{
    Entity, IntoElement, Modifiers, MouseButton, Render, TestAppContext, Window, div, point,
    prelude::*, px, size,
};

struct Host(Entity<Root>);

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let body = self
            .0
            .update(cx, |root, cx| root.overlay_body(1280., 720., window, cx));
        div().w(px(1280.)).h(px(720.)).child(body)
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
fn unlocked_widgets_block_overlay_background_and_locked_passes_through() {
    window_test(|app| {
        let (requests, _queue) = request_channel();
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let root = app.new(|cx| Root::new(requests, updates, cx));
        root.update(app, |root, cx| {
            root.stores.current_user = Some(
                dc_state::User::from_value(&serde_json::json!({
                    "id": "1",
                    "username": "tester"
                }))
                .unwrap(),
            );
            root.overlay_change_layout(|layout| {
                layout.reset(&mut super::new_widget_id);
                true
            });
            root.script_overlay(&["global", "on"], cx);
            root.script_overlay(&["game", "on"], cx);
            root.script_overlay(&["demo"], cx);
            assert!(
                root.overlay_target().is_some(),
                "overlay demo target not active"
            );
            root.overlay.locked = false;
            root.overlay.show_widgets = true;
            cx.notify();
        });

        let shown = root.clone();
        let (_, cx) = app.add_window_view(|_, cx| {
            cx.observe(&shown, |_, _, cx| cx.notify()).detach();
            Host(shown)
        });
        cx.simulate_resize(size(px(1280.), px(720.)));
        cx.run_until_parked();

        let widget = cx
            .debug_bounds("overlay-widget-VOICE_V3")
            .expect("no overlay widget bounds");
        let title = cx
            .debug_bounds("overlay-title-VOICE_V3")
            .expect("no overlay widget title bounds");
        let browse = cx
            .debug_bounds("overlay-widgets-browse-button")
            .expect("no overlay browse button");

        // Left and right presses on a widget's empty corner must not lock the overlay or open background menu.
        let corner = point(widget.left() + px(4.), widget.top() + px(4.));
        cx.simulate_click(corner, Modifiers::none());
        cx.simulate_mouse_down(corner, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(corner, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |root, _| {
            assert!(!root.overlay.locked, "widget press locked overlay");
            assert!(
                root.overlay.menu.is_none(),
                "widget right press opened background menu"
            );
        });

        // Left and right presses on a widget title pill must not lock the overlay or open background menu.
        cx.simulate_click(title.center(), Modifiers::none());
        cx.simulate_mouse_down(title.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(title.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |root, _| {
            assert!(!root.overlay.locked, "title pill press locked overlay");
            assert!(
                root.overlay.menu.is_none(),
                "title pill right press opened background menu"
            );
        });

        // Right press on a toolbar button must not open the background menu.
        cx.simulate_mouse_down(browse.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(browse.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |root, _| {
            assert!(
                root.overlay.menu.is_none(),
                "toolbar right press opened background menu"
            );
        });

        // Empty background right press still opens the background menu, and left press still locks the overlay.
        let empty_bg = point(px(640.), px(520.));
        cx.simulate_mouse_down(empty_bg, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(empty_bg, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |root, _| {
            assert_eq!(
                root.overlay.menu.as_ref().map(|m| m.kind),
                Some(Menu::Background),
                "empty background right press did not open background menu"
            );
        });

        // Dismiss the background menu, then verify left press on empty background locks the overlay.
        root.update(cx, |root, cx| {
            root.overlay.menu = None;
            cx.notify();
        });
        cx.run_until_parked();

        cx.simulate_click(empty_bg, Modifiers::none());
        cx.run_until_parked();
        root.read_with(cx, |root, _| {
            assert!(
                root.overlay.locked,
                "empty background click did not lock overlay"
            );
            assert_eq!(
                root.overlay_hit(640., 520.),
                zones::Hit::Through,
                "locked overlay did not pass clicks outside zones through to the game"
            );
        });
    });
}
