// SPDX-License-Identifier: GPL-3.0-or-later

//! macOS tray menu: the delay test button as a custom view of its menu item.
//!
//! AppKit stops delivering mouse events to such a view once the menu has been
//! shown twice (SO 15075033), so the view retakes the window's key status and
//! rebuilds its tracking area. Why a view at all: `docs/architecture.md`
//! ("Tray surfaces").

use crate::tray_delay::{ClickInFlight, DelayScope};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{
    define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSAutoresizingMaskOptions, NSBezierPath, NSColor, NSEvent,
    NSEventMask, NSEventTrackingRunLoopMode, NSEventType, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSTrackingArea, NSTrackingAreaOptions, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindow,
};
use objc2_foundation::{
    NSAttributedString, NSDate, NSDictionary, NSEdgeInsets, NSPoint, NSRect, NSSize, NSString,
};
use std::cell::{Cell, RefCell};
use tauri::AppHandle;

/// Matches the height macOS gives a menu row, so the item's shape is unchanged.
const ROW_HEIGHT: f64 = 22.0;

/// Width before the menu places the row; `fit_to_container` then matches it.
const FALLBACK_WIDTH: f64 = 200.0;

/// The indent macOS gives a menu item's title.
const LABEL_INSET: f64 = 14.0;

/// The inset macOS gives the highlight under the pointer.
const HIGHLIGHT_INSET_X: f64 = 5.0;
const HIGHLIGHT_INSET_Y: f64 = 1.0;
const HIGHLIGHT_RADIUS: f64 = 4.0;

/// Long enough for any real click, short enough that a lost release cannot hold
/// the main thread.
const TRACKING_TIMEOUT: f64 = 3.0;

thread_local! {
    /// One image serves every row; cap insets stretch it to the row's size.
    static HIGHLIGHT_MASK: RefCell<Option<Retained<NSImage>>> = const { RefCell::new(None) };
}

/// The label text and whether the row takes a click.
struct DelayLabelIvars {
    /// As the menu model carried it at the last refresh.
    label: RefCell<String>,
    /// False while any test runs.
    enabled: Cell<bool>,
}

define_class!(
    /// Draws above the highlight and takes no mouse events: the press belongs
    /// to the row around it, which keeps the menu open.
    #[unsafe(super(NSView))]
    #[name = "IceBoxDelayLabelView"]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelayLabelIvars]
    struct DelayLabelView;

    impl DelayLabelView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let text = self.attributed_label();
            let size = text.size();
            let bounds = self.bounds();
            // Not flipped: a rect as tall as the text centres it.
            text.drawInRect(NSRect::new(
                NSPoint::new(LABEL_INSET, (bounds.size.height - size.height) / 2.0),
                NSSize::new(
                    (bounds.size.width - LABEL_INSET - HIGHLIGHT_INSET_X).max(0.0),
                    size.height,
                ),
            ));
        }

        /// The press belongs to the row, not to this text.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl DelayLabelView {
    /// The row sets the frame.
    fn new(mtm: MainThreadMarker, label: &str, enabled: bool) -> Retained<Self> {
        let ivars = DelayLabelIvars {
            label: RefCell::new(label.to_string()),
            enabled: Cell::new(enabled),
        };
        let this = mtm.alloc().set_ivars(ivars);
        // SAFETY: `initWithFrame:` is NSView's designated initializer, and the
        // ivars it may touch were set just above.
        unsafe {
            msg_send![
                super(this),
                initWithFrame: NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(FALLBACK_WIDTH, ROW_HEIGHT),
                )
            ]
        }
    }

    /// Draw `label` from now on, in the colour of a row that does or does not
    /// take a click.
    fn set_label(&self, label: &str, enabled: bool) {
        let ivars = self.ivars();
        ivars.label.replace(label.to_string());
        ivars.enabled.set(enabled);
        self.setNeedsDisplay(true);
    }

    /// The menu's font in the label colour, greyed out when the row takes no
    /// click.
    fn attributed_label(&self) -> Retained<NSAttributedString> {
        let ivars = self.ivars();
        let label = ivars.label.borrow();
        // `0.0` asks AppKit for the size the menus themselves use.
        let font = NSFont::menuFontOfSize(0.0);
        let color = if ivars.enabled.get() {
            NSColor::labelColor()
        } else {
            NSColor::disabledControlTextColor()
        };
        let values: [&AnyObject; 2] = [&font, &color];
        // SAFETY: AppKit's attribute-name constants are `&'static` keys, valid
        // for as long as the dictionary that copies them.
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
        let attributes = NSDictionary::from_slices(&keys, &values);
        let text = NSString::from_str(&label);
        // SAFETY: each key is AppKit's attribute name, and each carries the
        // value AppKit documents it to take (an `NSFont`, an `NSColor`).
        unsafe { NSAttributedString::new_with_attributes(&text, &attributes) }
    }
}

/// Clickability, the test a click starts, hover state, and the drawing views.
struct DelayButtonIvars {
    /// False while any test runs.
    enabled: Cell<bool>,
    /// The page whose test a click starts.
    scope: DelayScope,
    /// The app to start the run with.
    app: AppHandle,
    /// While true the row is lit.
    hovered: Cell<bool>,
    /// A press that leaves the row again is not a click on it.
    pressed: Cell<bool>,
    /// The material behind the label, up only while the row is lit.
    highlight: RefCell<Option<Retained<NSVisualEffectView>>>,
    /// The label drawn over that material.
    label: RefCell<Option<Retained<DelayLabelView>>>,
}

define_class!(
    /// One node page's delay test button. It handles its own mouse events, so
    /// a click leaves the menu open.
    #[unsafe(super(NSView))]
    #[name = "IceBoxDelayButtonView"]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelayButtonIvars]
    struct DelayButtonView;

    impl DelayButtonView {
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            self.update_highlight();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let ivars = self.ivars();
            ivars.hovered.set(false);
            ivars.pressed.set(false);
            self.update_highlight();
        }

        /// Tracking the press is what keeps the menu open: the row takes the
        /// release out of the queue, so the menu never sees this click complete.
        /// A disabled row swallows the press too — letting it through would
        /// close the menu and cancel the running test it stands for.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            let _click = ClickInFlight::begin();
            if self.ivars().enabled.get() {
                let ivars = self.ivars();
                ivars.pressed.set(true);
                ivars.hovered.set(true);
                self.update_highlight();
            }
            self.track_press();
        }

        /// A press that never reached [`Self::track_press`] still runs.
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let _click = ClickInFlight::begin();
            if !self.ivars().pressed.replace(false) {
                return;
            }
            self.end_press(self.contains(event));
        }

        /// Without this the row stops receiving mouse events once its menu has
        /// been shown a second time (see the module docs).
        #[unsafe(method(viewWillMoveToWindow:))]
        fn view_will_move_to_window(&self, new_window: Option<&NSWindow>) {
            // SAFETY: `super` is NSView's own implementation of the method, and
            // the message returns nothing.
            let () = unsafe { msg_send![super(self), viewWillMoveToWindow: new_window] };
            if let Some(window) = new_window {
                if !window.isKeyWindow() {
                    window.becomeKeyWindow();
                }
            }
            // Rebuild the tracked area through the method AppKit itself calls.
            // SAFETY: `updateTrackingAreas` is NSView's own method and it returns nothing.
            let () = unsafe { msg_send![self, updateTrackingAreas] };
            self.fit_to_container();
            // The row was just placed: read the pointer instead of waiting for
            // an event that may not come.
            self.refresh_hover();
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            // SAFETY: `super` is NSView's own implementation of the method, and
            // the message returns nothing.
            let () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            self.fit_to_container();
        }

        /// Rebuild the hover area to the row's current size; AppKit calls this
        /// when the geometry changes, and [`Self::view_will_move_to_window`]
        /// calls it for the same reason.
        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: `super` is NSView's own implementation of the method, and
            // the message returns nothing.
            let () = unsafe { msg_send![super(self), updateTrackingAreas] };
            self.rebuild_tracking_area();
        }

        /// A row under a window that is not key still takes the first click.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
    }
);

impl DelayButtonView {
    /// The material, the label over it, clickability, and the test a click
    /// starts.
    fn new(
        mtm: MainThreadMarker,
        app: &AppHandle,
        label: &str,
        enabled: bool,
        scope: DelayScope,
    ) -> Retained<Self> {
        let ivars = DelayButtonIvars {
            enabled: Cell::new(enabled),
            scope,
            app: app.clone(),
            hovered: Cell::new(false),
            pressed: Cell::new(false),
            highlight: RefCell::new(None),
            label: RefCell::new(None),
        };
        let this = mtm.alloc().set_ivars(ivars);
        // SAFETY: `initWithFrame:` is NSView's designated initializer, and the
        // ivars it may touch were set just above.
        let view: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithFrame: NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(FALLBACK_WIDTH, ROW_HEIGHT),
                )
            ]
        };
        // Subviews draw in insertion order: highlight first, label over it.
        let highlight = highlight_view(mtm, highlight_rect(view.bounds()));
        view.addSubview(&highlight);
        let label = DelayLabelView::new(mtm, label, enabled);
        label.setFrame(view.bounds());
        label.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        view.addSubview(&label);
        *view.ivars().highlight.borrow_mut() = Some(highlight);
        *view.ivars().label.borrow_mut() = Some(label);
        view
    }

    /// Follow a press to its release and run when it lands inside. Taking the
    /// release stops the menu from seeing a selection and closing. Only this
    /// press's events are removed from the queue.
    fn track_press(&self) {
        let Some(window) = self.window() else {
            self.end_press(false);
            return;
        };
        // The deadline keeps a lost release from holding the main thread.
        let deadline = NSDate::now().dateByAddingTimeInterval(TRACKING_TIMEOUT);
        let mask = NSEventMask::LeftMouseUp | NSEventMask::LeftMouseDragged;
        // SAFETY: AppKit's own run-loop mode constant; reading it only borrows
        // the string it names.
        let mode = unsafe { NSEventTrackingRunLoopMode };
        while let Some(event) =
            window.nextEventMatchingMask_untilDate_inMode_dequeue(mask, Some(&deadline), mode, true)
        {
            let inside = self.contains(&event);
            let ivars = self.ivars();
            ivars.hovered.set(inside);
            self.update_highlight();
            if event.r#type() == NSEventType::LeftMouseUp {
                self.end_press(inside);
                return;
            }
        }
        // The deadline passed with the press still down: nothing to act on.
        self.end_press(false);
    }

    /// Drop the pressed state and run when the release landed inside.
    fn end_press(&self, released_inside: bool) {
        let ivars = self.ivars();
        ivars.pressed.set(false);
        ivars.hovered.set(released_inside);
        self.update_highlight();
        if released_inside && ivars.enabled.get() {
            crate::tray_delay::start(&ivars.app, ivars.scope.clone());
        }
    }

    /// Retitling instead of rebuilding keeps the subviews the open menu laid out.
    fn set_label(&self, label: &str, enabled: bool) {
        self.ivars().enabled.set(enabled);
        if let Some(view) = self.ivars().label.borrow().as_ref() {
            view.set_label(label, enabled);
        }
        self.refresh_hover();
    }

    /// Lit only while the row takes a click and is hovered.
    fn update_highlight(&self) {
        let ivars = self.ivars();
        let lit = ivars.enabled.get() && ivars.hovered.get();
        if let Some(highlight) = ivars.highlight.borrow().as_ref() {
            highlight.setHidden(!lit);
        }
    }

    /// A refresh carries no event, and a stale state would leave a row lit.
    fn refresh_hover(&self) {
        let ivars = self.ivars();
        if ivars.pressed.get() {
            // The press tracking owns the state until it ends.
            return;
        }
        let hovered = self
            .window()
            .is_some_and(|window| self.contains_point(window.mouseLocationOutsideOfEventStream()));
        ivars.hovered.set(hovered);
        self.update_highlight();
    }

    /// Whether `event` landed inside the row.
    fn contains(&self, event: &NSEvent) -> bool {
        self.contains_point(event.locationInWindow())
    }

    /// `point` is in window coordinates.
    fn contains_point(&self, point: NSPoint) -> bool {
        let point = self.convertPoint_fromView(point, None);
        let bounds = self.bounds();
        point.x >= bounds.origin.x
            && point.x <= bounds.origin.x + bounds.size.width
            && point.y >= bounds.origin.y
            && point.y <= bounds.origin.y + bounds.size.height
    }

    /// The container's width is only known once the menu placed the view.
    fn fit_to_container(&self) {
        // SAFETY: reading the superview of a view that is being placed is
        // what the placement itself does.
        let Some(container) = (unsafe { self.superview() }) else {
            return;
        };
        let width = container.bounds().size.width;
        if width > 0.0 && (self.frame().size.width - width).abs() > 0.5 {
            self.setFrameSize(NSSize::new(width, ROW_HEIGHT));
        }
    }

    /// Span the row's current bounds.
    fn rebuild_tracking_area(&self) {
        for area in self.trackingAreas().iter() {
            self.removeTrackingArea(&area);
        }
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::EnabledDuringMouseDrag
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: `InVisibleRect` makes the area follow the visible rect, so
        // the rect argument is ignored; the view owns the area.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                self.bounds(),
                options,
                Some(self),
                None,
            )
        };
        self.addTrackingArea(&area);
    }
}

/// The inner rectangle the menu itself would light up.
fn highlight_rect(row: NSRect) -> NSRect {
    NSRect::new(
        NSPoint::new(HIGHLIGHT_INSET_X, HIGHLIGHT_INSET_Y),
        NSSize::new(
            (row.size.width - 2.0 * HIGHLIGHT_INSET_X).max(0.0),
            (row.size.height - 2.0 * HIGHLIGHT_INSET_Y).max(0.0),
        ),
    )
}

/// Cap insets hold the corners at [`HIGHLIGHT_RADIUS`] however wide the row
/// gets; the material alone draws square corners.
fn highlight_mask() -> Retained<NSImage> {
    HIGHLIGHT_MASK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(mask) = slot.as_ref() {
            return mask.clone();
        }
        let radius = HIGHLIGHT_RADIUS;
        let size = NSSize::new(2.0 * radius + 1.0, 2.0 * radius + 1.0);
        let handler = RcBlock::new(move |_rect: NSRect| -> Bool {
            NSColor::blackColor().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(NSPoint::new(0.0, 0.0), size),
                radius,
                radius,
            )
            .fill();
            Bool::YES
        });
        let mask = NSImage::imageWithSize_flipped_drawingHandler(size, false, &handler);
        mask.setCapInsets(NSEdgeInsets {
            top: radius,
            left: radius,
            bottom: radius,
            right: radius,
        });
        *slot = Some(mask.clone());
        mask
    })
}

/// The menu-selection material, clipped to the row's rounded rectangle. AppKit
/// draws none for an item whose view takes the click.
fn highlight_view(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSVisualEffectView> {
    let view = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    view.setMaterial(NSVisualEffectMaterial::Selection);
    view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    view.setState(NSVisualEffectState::Active);
    view.setEmphasized(true);
    view.setMaskImage(Some(&highlight_mask()));
    // The highlight grows with the row, not with its margins.
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    view.setHidden(true);
    view
}

/// `None` when there is no main thread to build the view on.
pub(crate) fn delay_button_view(
    app: &AppHandle,
    label: &str,
    enabled: bool,
    scope: DelayScope,
) -> Option<Retained<NSView>> {
    let mtm = MainThreadMarker::new()?;
    let view = DelayButtonView::new(mtm, app, label, enabled, scope);
    // The container spans the row and keeps it across menu layout passes.
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    Some(Retained::into_super(view))
}

/// `false` means the view belongs to someone else and the caller must set its
/// own. Retitling keeps the subview the open menu laid out.
pub(crate) fn retitle_button_view(view: Retained<NSView>, label: &str, enabled: bool) -> bool {
    let Ok(button) = view.downcast::<DelayButtonView>() else {
        return false;
    };
    button.set_label(label, enabled);
    true
}
