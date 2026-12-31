//! A native component shows the children of its element in views of its own
//! (`insert_named_child`): each fills the view it was put in, also when that
//! gets another size, takes presses and Tab where AppKit has it, and leaves
//! with its element.
//! The children of a component that takes none stay where the element lays
//! them out. Read from a real `AppView` in a window.
//!
//! `NSH_COMPONENT_CHILDREN_CHECK_ONLY=1` runs this check alone.
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use nsh_base::input;
use nsh_core::{element::desktop::window, prelude::*};
use nsh_platform_macos::{
    self as platform, ComponentContext, NativeComponent,
    objc2::{MainThreadMarker, MainThreadOnly, Message, msg_send, rc::Retained, sel},
    objc2_app_kit::{
        NSAccessibility, NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
        NSTextField, NSView, NSWindow,
    },
    objc2_foundation::{
        NSDate, NSDefaultRunLoopMode, NSPoint, NSProcessInfo, NSRect, NSRunLoop, NSSize,
    },
};

const PANES: &str = "children-test.panes";
const PLAIN: &str = "children-test.plain";
const TITLE: &str = "Component children";

/// The width of the first pane; the second has what is left.
const LEFT: f64 = 100.0;
const SIZE: NSSize = NSSize::new(300.0, 120.0);

static PRESSES: AtomicUsize = AtomicUsize::new(0);
/// The names the children came with, and their places among all.
static PLACES: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

thread_local! {
    static CONTEXT: RefCell<Option<ComponentContext>> = const { RefCell::new(None) };
    static RIGHT: RefCell<Option<Retained<NSView>>> = const { RefCell::new(None) };
}

/// Two views beside each other, for the children `left` and `right`.
struct Panes {
    view: Retained<NSView>,
    left: Retained<NSView>,
    right: Retained<NSView>,
}

impl Panes {
    fn new(mtm: MainThreadMarker) -> Self {
        let part = |x: f64, width: f64| {
            let frame = NSRect::new(NSPoint::new(x, 0.0), NSSize::new(width, SIZE.height));
            NSView::initWithFrame(NSView::alloc(mtm), frame)
        };
        let view = part(0.0, SIZE.width);
        let (left, right) = (part(0.0, LEFT), part(LEFT, SIZE.width - LEFT));
        view.addSubview(&left);
        view.addSubview(&right);
        RIGHT.set(Some(right.clone()));
        Panes { view, left, right }
    }
}

impl NativeComponent for Panes {
    fn view(&self) -> Retained<NSView> {
        self.view.clone()
    }

    fn set_prop(&mut self, _name: &str, _value: Option<&serde_json::Value>) {}

    fn insert_named_child(&mut self, child: &NSView, index: usize, name: Option<&str>) -> bool {
        let pane = match name {
            Some("left") => &self.left,
            Some("right") => &self.right,
            // Its name comes after it.
            _ => return false,
        };
        let place = name.map(|name| (name.to_string(), index));
        PLACES.lock().unwrap().extend(place);
        pane.addSubview(child);
        true
    }
}

struct Plain(Retained<NSView>);

impl NativeComponent for Plain {
    fn view(&self) -> Retained<NSView> {
        self.0.clone()
    }

    fn set_prop(&mut self, _name: &str, _value: Option<&serde_json::Value>) {}
}

#[component]
fn Page() -> impl IntoElement {
    window()
        .id("children")
        .title(TITLE)
        .default_size(size(px(320.0), px(240.0)))
        .content(content)
}

fn content() -> View {
    let has_left = signal(true);
    let field = |id| input().test_id(id).w(px(80.0)).h(px(24.0));
    view()
        .size_full()
        .child(
            nsh_core::element::native(PANES)
                .test_id("panes")
                .w(px(SIZE.width as f32))
                .h(px(SIZE.height as f32))
                .on_native_event(move |event: &NativeEvent| has_left.set(event.data == true))
                .child(when(
                    move || has_left.get(),
                    move || {
                        view()
                            .native_id("left")
                            .test_id("left")
                            .child(field("in-left"))
                    },
                ))
                .child(
                    view()
                        .native_id("right")
                        .test_id("right")
                        .child(field("in-right"))
                        .child(
                            view()
                                .test_id("button")
                                .focusable(false)
                                .w(px(80.0))
                                .h(px(40.0))
                                .on_press(|| {
                                    PRESSES.fetch_add(1, Ordering::SeqCst);
                                }),
                        ),
                ),
        )
        .child(
            nsh_core::element::native(PLAIN)
                .test_id("plain")
                .w(px(200.0))
                .h(px(40.0))
                .child(
                    view()
                        .absolute()
                        .top(px(10.0))
                        .left(px(30.0))
                        .size(px(20.0))
                        .test_id("behind"),
                ),
        )
        .child(field("after"))
}

fn find(view: &NSView, id: &str) -> Option<Retained<NSView>> {
    let own = view.accessibilityIdentifier();
    if own.is_some_and(|own| own.to_string() == id) {
        return Some(view.retain());
    }
    view.subviews().iter().find_map(|child| find(&child, id))
}

fn field(view: &NSView) -> Option<Retained<NSTextField>> {
    let own = view.downcast_ref::<NSTextField>();
    own.map(Message::retain)
        .or_else(|| view.subviews().iter().find_map(|child| field(&child)))
}

/// The test id of the input whose field edits now.
fn edited(root: &NSView) -> Option<&'static str> {
    let ids = ["in-left", "in-right", "after"];
    ids.into_iter().find(|id| {
        let field = find(root, id).and_then(|input| field(&input));
        field.is_some_and(|field| field.currentEditor().is_some())
    })
}

fn tab(window: &NSWindow, backward: bool) {
    let responder = window.firstResponder().expect("a field edits");
    let command = match backward {
        true => sel!(insertBacktab:),
        false => sel!(insertTab:),
    };
    // SAFETY: the first responder is the field editor, an NSTextView.
    unsafe {
        let _: () = msg_send![&*responder, doCommandBySelector: command];
    }
}

/// A click at `point` of `view`, as the window gets it.
fn click(window: &NSWindow, view: &NSView, point: NSPoint) {
    let place = view.convertPoint_toView(point, None);
    let time = NSProcessInfo::processInfo().systemUptime();
    for (kind, time) in [
        (NSEventType::LeftMouseDown, time),
        (NSEventType::LeftMouseUp, time + 0.05),
    ] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            place,
            NSEventModifierFlags::empty(),
            time,
            window.windowNumber(),
            None,
            0,
            1,
            1.0,
        );
        // As the application's current event, which AppKit's own are.
        let app = NSApplication::sharedApplication(MainThreadMarker::from(window));
        app.postEvent_atStart(&event.unwrap(), false);
        // SAFETY: AppKit's immutable default run-loop mode.
        let mode = unsafe { NSDefaultRunLoopMode };
        let soon = NSDate::dateWithTimeIntervalSinceNow(0.5);
        let mask = NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp;
        let next =
            app.nextEventMatchingMask_untilDate_inMode_dequeue(mask, Some(&soon), mode, true);
        app.sendEvent(&next.expect("the event comes"));
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what} never happened");
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.005));
    }
}

pub(super) fn run() {
    let mtm = MainThreadMarker::new().expect("the checks run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.finishLaunching();
    let view = platform::AppView::new(
        mtm,
        platform::AppOptions {
            size: (320, 240),
            ..Default::default()
        },
    );
    view.register_component(
        PANES,
        Rc::new(
            move |context: ComponentContext| -> Box<dyn NativeComponent> {
                CONTEXT.set(Some(context));
                Box::new(Panes::new(mtm))
            },
        ),
    );
    view.register_component(
        PLAIN,
        Rc::new(move |_: ComponentContext| -> Box<dyn NativeComponent> {
            Box::new(Plain(NSView::new(mtm)))
        }),
    );
    view.load(platform::App::Rust(platform::Root::of::<Page>()));
    let find_window = || {
        let mut windows = app.windows().into_iter();
        windows.find(|window| window.title().to_string() == TITLE)
    };
    until("the window opens", || find_window().is_some());
    let window = find_window().unwrap();
    let root = window.contentView().expect("it has content");
    until("the children mount", || {
        find(&root, "right").is_some_and(|right| right.frame().size.width == 200.0)
            && find(&root, "after").is_some()
    });

    // Each is in the pane its name says, and fills it from the corner.
    let places = || {
        let mut places = std::mem::take(&mut *PLACES.lock().unwrap());
        places.sort();
        places
    };
    assert_eq!(places(), [("left".into(), 0), ("right".into(), 1)]);
    let place = |id: &str| {
        let child = find(&root, id).expect("the child is there");
        let panes = find(&root, "panes").unwrap();
        (
            child.frame(),
            child
                .convertPoint_toView(NSPoint::new(0.0, 0.0), Some(&panes))
                .x,
        )
    };
    let filled = |width| NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, SIZE.height));
    assert_eq!(place("left"), (filled(LEFT), 0.0));
    assert_eq!(place("right"), (filled(200.0), LEFT));

    // One that the component leaves alone is where its element has it.
    let behind = find(&root, "behind").expect("it is there");
    assert_eq!(behind.frame().origin, NSPoint::new(30.0, 10.0));

    // A press reaches the view AppKit shows there.
    let button = find(&root, "button").expect("the button is there");
    click(&window, &button, NSPoint::new(40.0, 20.0));
    until("the press", || PRESSES.load(Ordering::SeqCst) == 1);

    // Tab goes through the children in their order, and on after them.
    let first = find(&root, "in-left").and_then(|input| field(&input));
    assert!(window.makeFirstResponder(Some(&first.expect("it has a field"))));
    until("the first field edits", || edited(&root) == Some("in-left"));
    for (backward, next) in [
        (false, "in-right"),
        (false, "after"),
        (true, "in-right"),
        (true, "in-left"),
    ] {
        tab(&window, backward);
        until(next, || edited(&root) == Some(next));
    }

    // It has the new size of its view as soon as that has it.
    let pane = RIGHT.with_borrow(Clone::clone).unwrap();
    pane.setFrameSize(NSSize::new(150.0, SIZE.height));
    assert_eq!(place("right").0, filled(150.0));
    let context = CONTEXT.with_borrow(Clone::clone).unwrap();

    // A child that leaves is out of its pane, and one that comes back is in it.
    context.emit("left", false.into());
    until("the child leaves", || find(&root, "left").is_none());
    assert_eq!(place("right"), (filled(150.0), LEFT));
    context.emit("left", true.into());
    until("the child comes back", || find(&root, "left").is_some());
    assert_eq!(places(), [("left".into(), 0)]);
    until("it has its size", || place("left") == (filled(LEFT), 0.0));

    window.close();
    CONTEXT.set(None);
    RIGHT.set(None);
    println!("component children: ok");
}
