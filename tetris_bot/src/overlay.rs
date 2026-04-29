//! Native macOS NSWindow overlay for drawing ghost pieces.
//!
//! Uses a transparent, click-through NSWindow for drawing.

#![allow(unexpected_cfgs)]
#![allow(dead_code)]

use std::sync::{atomic::Ordering, Arc};

use cocoa::appkit::{
    NSBackingStoreBuffered, NSColor, NSRectFill, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use cocoa::base::{id, nil, NO, YES};
use cocoa::foundation::{NSPoint, NSRect, NSSize};
use objc::{msg_send, sel, sel_impl};

use crate::ai::OverlayPlacement;
use crate::BotState;

// Padding around the board so the HOLD indicator fits.
const PAD_LEFT: f64 = 120.0;
const PAD_TOP: f64 = 10.0;
const PAD_RIGHT: f64 = 10.0;
const PAD_BOTTOM: f64 = 10.0;

use crate::vision::CellColor;

/// Returns an RGBA tuple for a piece at the given opacity.
fn ghost_color(piece: CellColor, opacity: u8) -> (f64, f64, f64, f64) {
    let (r, g, b) = match piece {
        CellColor::I => (0.0, 220.0, 220.0),
        CellColor::O => (220.0, 220.0, 0.0),
        CellColor::T => (160.0, 0.0, 220.0),
        CellColor::S => (0.0, 220.0, 0.0),
        CellColor::Z => (220.0, 0.0, 0.0),
        CellColor::J => (0.0, 0.0, 220.0),
        CellColor::L => (220.0, 130.0, 0.0),
        _ => (180.0, 180.0, 180.0),
    };
    (r / 255.0, g / 255.0, b / 255.0, opacity as f64 / 255.0)
}

/// Brighter outline variant.
fn outline_color(piece: CellColor, opacity: u8) -> (f64, f64, f64, f64) {
    let (r, g, b, _) = ghost_color(piece, opacity);
    (r, g, b, (opacity as f64 + 80.0) / 255.0)
}

/// Draw a single placement's ghost cells onto the view.
fn draw_ghost_cells(pl: &OverlayPlacement, board_x: f64, board_y: f64, cell_sz: f64, opacity: u8) {
    let (r, g, b, a) = ghost_color(pl.piece_color, opacity);
    let (or, og, ob, oa) = outline_color(pl.piece_color, opacity);

    for &(col, row) in &pl.cells {
        if col < 0 || col >= 10 || row < 0 || row >= 20 {
            continue;
        }
        let px = board_x + col as f64 * cell_sz;
        let py = board_y + (19 - row) as f64 * cell_sz;
        let cw = cell_sz;
        let ch = cell_sz;

        set_draw_color(or, og, ob, oa);
        unsafe {
            NSRectFill(NSRect::new(NSPoint::new(px, py), NSSize::new(cw, ch)));
        }

        set_draw_color(r, g, b, a);
        unsafe {
            NSRectFill(NSRect::new(
                NSPoint::new(px + 2.0, py + 2.0),
                NSSize::new(cw - 4.0, ch - 4.0),
            ));
        }
    }
}

fn set_draw_color(r: f64, g: f64, b: f64, a: f64) {
    unsafe {
        let color = id::colorWithRed_green_blue_alpha_(nil, r, g, b, a);
        let _: () = msg_send![color, set];
    }
}

/// Spawn the overlay on the calling thread (blocks forever).
pub fn run_overlay(
    state: Arc<BotState>,
    board_screen_x: f64,
    board_screen_y: f64,
    cell_size: f64,
    ghost_opacity: u8,
) {
    unsafe {
        overlay_loop(
            state,
            board_screen_x,
            board_screen_y,
            cell_size,
            ghost_opacity,
        );
    }
}

unsafe fn overlay_loop(
    state: Arc<BotState>,
    board_x: f64,
    board_y: f64,
    cell_sz: f64,
    opacity: u8,
) {
    // ---- window dimensions (covers board + margins) ----
    let board_pw = (10.0 * cell_sz).ceil();
    let board_ph = (20.0 * cell_sz).ceil();

    let win_x = (board_x - PAD_LEFT).max(0.0);
    let win_y = (board_y - PAD_BOTTOM).max(0.0);
    let win_w = board_pw + PAD_LEFT + PAD_RIGHT;
    let win_h = board_ph + PAD_TOP + PAD_BOTTOM;

    // Local-coordinate origin of the board inside the window.
    let local_board_x = PAD_LEFT;
    let local_board_y = PAD_BOTTOM;

    // Create the window
    let content_rect = NSRect::new(NSPoint::new(win_x, win_y), NSSize::new(win_w, win_h));

    let window = NSWindow::alloc(nil).initWithContentRect_styleMask_backing_defer_(
        content_rect,
        NSWindowStyleMask::NSBorderlessWindowMask,
        NSBackingStoreBuffered,
        NO, // defer
    );

    // Set window properties for overlay
    window.setLevel_(3);
    window.setBackgroundColor_(id::clearColor(nil));
    window.setOpaque_(NO);
    window.setHasShadow_(NO);
    window.setIgnoresMouseEvents_(YES);
    window.setCollectionBehavior_(
        NSWindowCollectionBehavior::NSWindowCollectionBehaviorCanJoinAllSpaces
            | NSWindowCollectionBehavior::NSWindowCollectionBehaviorStationary,
    );

    let _ = window.orderFront_(nil);

    // ---- render loop ----
    loop {
        // Get the content view
        let content_view = window.contentView();

        if content_view.is_null() {
            std::thread::sleep(std::time::Duration::from_millis(16));
            continue;
        }

        let bounds = content_view.bounds();

        let enabled = state.enabled.load(Ordering::Relaxed);
        let paused = state.paused.load(Ordering::Relaxed);

        let _: () = msg_send![content_view, lockFocus];
        set_draw_color(0.0, 0.0, 0.0, 0.0);
        NSRectFill(bounds);

        if enabled && !paused {
            let suggestion = state.current_suggestion.lock().unwrap().clone();

            if let Some(sg) = suggestion {
                // Draw the best placement chosen by Cold Clear.
                draw_ghost_cells(&sg.best, local_board_x, local_board_y, cell_sz, opacity);
            }
        }

        let _: () = msg_send![content_view, unlockFocus];
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
}
