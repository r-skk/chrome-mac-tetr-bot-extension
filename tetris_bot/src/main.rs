mod ai;
mod capture;
mod config;
mod extension_api;
mod overlay;
mod vision;

use ai::PlacementAction;
use anyhow::Result;
use core_graphics::display::CGDisplay;
use core_graphics::event::{CGEvent, CGKeyCode, EventField};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

/// Shared state between bot thread and GUI.
pub struct BotState {
    pub enabled: AtomicBool,
    pub paused: AtomicBool,
    pub status_text: Mutex<String>,
    /// Current AI suggestion (direct + hold placements) for the overlay.
    pub current_suggestion: Mutex<Option<ai::AiSuggestion>>,
    /// Latest vision confidence (0–100). Stored as u8 percentage for lock-free access.
    pub vision_confidence_pct: std::sync::atomic::AtomicU8,
}

impl BotState {
    fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            status_text: Mutex::new("Stopped".into()),
            current_suggestion: Mutex::new(None),
            vision_confidence_pct: std::sync::atomic::AtomicU8::new(100),
        }
    }

    fn set_status(&self, s: &str) {
        *self.status_text.lock().unwrap() = s.into();
    }
}

/// Convert virtual key code to CGKeyCode for macOS
fn vk_to_keycode(vk: u16) -> Option<CGKeyCode> {
    match vk {
        // Function keys
        0x70 => Some(0x60), // F1
        0x71 => Some(0x61), // F2
        0x72 => Some(0x62), // F3
        0x73 => Some(0x63), // F4
        0x74 => Some(0x64), // F5
        0x75 => Some(0x65), // F6
        0x76 => Some(0x66), // F7
        0x77 => Some(0x67), // F8
        0x78 => Some(0x68), // F9
        0x79 => Some(0x69), // F10
        0x7A => Some(0x6A), // F11
        0x7B => Some(0x6B), // F12
        // Number keys
        0x30 => Some(0x1D), // 0
        0x31 => Some(0x12), // 1
        0x32 => Some(0x13), // 2
        0x33 => Some(0x14), // 3
        0x34 => Some(0x15), // 4
        0x35 => Some(0x17), // 5
        0x36 => Some(0x16), // 6
        0x37 => Some(0x1A), // 7
        0x38 => Some(0x1C), // 8
        0x39 => Some(0x19), // 9
        // Letter keys (A-Z)
        0x41..=0x5A => Some(vk - 0x41),
        _ => None,
    }
}

fn key_just_pressed(vk: u16) -> bool {
    // Use CGEventSource to check current key state
    let source = match CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        Ok(source) => source,
        Err(_) => return false,
    };
    if let Some(keycode) = vk_to_keycode(vk) {
        if let Some(event) = CGEvent::new(source).ok() {
            return event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE)
                == keycode as i64;
        }
    }
    false
}

fn infer_spawned_piece(
    previous_queue: &[vision::CellColor],
    current_queue: &[vision::CellColor],
) -> Option<vision::CellColor> {
    let spawned = *previous_queue.first()?;
    if previous_queue.len() < 2 || current_queue.is_empty() {
        return None;
    }

    let comparable = (previous_queue.len() - 1).min(current_queue.len());
    if previous_queue[1..=comparable] == current_queue[..comparable] {
        Some(spawned)
    } else {
        None
    }
}

fn run_bot(state: Arc<BotState>, cfg: config::BotConfig) {
    let mut capturer = match capture::ScreenCapture::new(&cfg.capture) {
        Ok(c) => c,
        Err(e) => {
            state.set_status(&format!("Capture init failed: {e}"));
            return;
        }
    };
    let mut board_reader = match vision::BoardReader::new(&cfg.vision) {
        Ok(b) => b,
        Err(e) => {
            state.set_status(&format!("Vision init failed: {e}"));
            return;
        }
    };
    let mut ai_engine = match ai::AiEngine::new(&cfg.ai) {
        Ok(a) => a,
        Err(e) => {
            state.set_status(&format!("AI init failed: {e}"));
            return;
        }
    };

    let vk_toggle = cfg.hotkeys.vk_toggle;
    let vk_pause = cfg.hotkeys.vk_pause;

    info!("All subsystems initialized. Entering main loop.");
    info!("Hotkeys: F9 = Start/Stop, F10 = Pause/Resume");
    state.set_status("Stopped");

    let target_frame_time = std::time::Duration::from_millis(1000 / cfg.capture.target_fps as u64);
    let mut waiting_for_move = false;
    let mut waiting_since: Option<std::time::Instant> = None;
    // Track the decision-relevant state so we recompute when the actual stack,
    // hold, queue, or piece changes, including repeated same-piece spawns.
    let mut locked_signature: Option<u64> = None;
    let mut last_next_queue: Vec<vision::CellColor> = Vec::new();
    // Pre-computed direct placements for upcoming queue pieces. These are
    // approximate until the primary request refines them, but remove the
    // visible "thinking" gap on piece spawn like the reference bot.
    let mut prefetch_cache: HashMap<vision::CellColor, ai::OverlayPlacement> = HashMap::new();

    loop {
        let frame_start = std::time::Instant::now();

        // Check hotkeys
        if key_just_pressed(vk_toggle) {
            let was_enabled = state.enabled.load(Ordering::Relaxed);
            state.enabled.store(!was_enabled, Ordering::Relaxed);
            if !was_enabled {
                state.paused.store(false, Ordering::Relaxed);
                waiting_for_move = false;
                locked_signature = None;
                last_next_queue.clear();
                prefetch_cache.clear();
                *state.current_suggestion.lock().unwrap() = None;
                // Reset AI engine so stale blocked workers don't linger
                if let Err(e) = ai_engine.reset() {
                    warn!("AI engine reset failed: {e}");
                }
                state.set_status("Running");
                info!("ESP STARTED");
            } else {
                locked_signature = None;
                last_next_queue.clear();
                prefetch_cache.clear();
                *state.current_suggestion.lock().unwrap() = None;
                state.set_status("Stopped");
                info!("ESP STOPPED");
            }
        }

        if key_just_pressed(vk_pause) && state.enabled.load(Ordering::Relaxed) {
            let was_paused = state.paused.load(Ordering::Relaxed);
            state.paused.store(!was_paused, Ordering::Relaxed);
            if !was_paused {
                state.set_status("Paused");
                info!("ESP PAUSED");
            } else {
                state.set_status("Running");
                info!("ESP RESUMED");
            }
        }

        if !state.enabled.load(Ordering::Relaxed) || state.paused.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
            continue;
        }

        // === Drain prefetch results into cache (always, even while waiting) ===
        for (color, placement) in ai_engine.drain_prefetch() {
            debug!("Prefetch cached: {:?}", color);
            prefetch_cache.insert(color, placement);
        }

        // === Poll for completed primary AI suggestion (non-blocking) ===
        if waiting_for_move {
            if let Some(suggestion) = ai_engine.poll_move() {
                waiting_for_move = false;
                waiting_since = None;
                debug!(
                    "Primary suggestion ready: action={:?} best={:?}",
                    suggestion.best_action, suggestion.best.cells
                );
                *state.current_suggestion.lock().unwrap() = Some(suggestion);
            } else if let Some(since) = waiting_since {
                // Timeout: if AI hasn't responded in 5 seconds, give up and allow resubmission
                if since.elapsed().as_secs_f64() > 5.0 {
                    warn!("AI move timeout — clearing wait flag");
                    waiting_for_move = false;
                    waiting_since = None;
                }
            }
        }

        // === Capture frame ===
        let frame = match capturer.grab_frame() {
            Ok(f) => f,
            Err(e) => {
                warn!("Frame capture failed: {e}");
                std::thread::sleep(std::time::Duration::from_millis(16));
                continue;
            }
        };

        // Skip heavy processing if the capturer returned a cached frame AND
        // our sentinel pixel check says nothing changed.
        if !capturer.frame_is_new && !board_reader.is_frame_dirty(&frame) {
            let elapsed = frame_start.elapsed();
            if elapsed < target_frame_time {
                std::thread::sleep(target_frame_time - elapsed);
            }
            continue;
        }

        // === Full vision pass ===
        let vision_start = std::time::Instant::now();
        let mut game_state = match board_reader.read_state(&frame) {
            Ok(s) => s,
            Err(e) => {
                warn!("Board read failed: {e}");
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
        };
        let vision_ms = vision_start.elapsed().as_secs_f64() * 1000.0;
        debug!("Vision: {vision_ms:.2}ms");

        // Update confidence display (always, even on low confidence frames)
        let conf_pct = (game_state.vision_confidence * 100.0).round() as u8;
        state
            .vision_confidence_pct
            .store(conf_pct, Ordering::Relaxed);

        let current_is_fresh = if game_state.current_piece.is_some() {
            true
        } else if let Some(piece) = infer_spawned_piece(&last_next_queue, &game_state.next_queue) {
            game_state.current_piece = Some(piece);
            debug!("Inferred spawned piece from queue shift: {:?}", piece);
            true
        } else {
            game_state.current_piece = None;
            false
        };
        last_next_queue = game_state.next_queue.clone();

        if !game_state.is_active || game_state.current_piece.is_none() {
            // No active piece — clear lock and ghost so next spawn triggers AI
            if locked_signature.is_some() {
                locked_signature = None;
                prefetch_cache.clear();
                *state.current_suggestion.lock().unwrap() = None;
                debug!("Piece gone — state lock cleared, ready for next spawn");
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }

        // === Vision confidence gate ===
        // If the board read is untrustworthy, don't feed bad state to the AI.
        let conf_threshold = board_reader.confidence_threshold();
        if game_state.vision_confidence < conf_threshold {
            warn!(
                "Vision confidence {:.0}% below threshold {:.0}% — skipping AI",
                game_state.vision_confidence * 100.0,
                conf_threshold * 100.0,
            );
            // Clear suggestion so the overlay shows nothing rather than a stale/wrong ghost
            *state.current_suggestion.lock().unwrap() = None;
            locked_signature = None;
            prefetch_cache.clear();
            std::thread::sleep(std::time::Duration::from_millis(50));
            continue;
        }

        if !current_is_fresh {
            locked_signature = None;
            prefetch_cache.clear();
            *state.current_suggestion.lock().unwrap() = None;
            debug!("Current piece is not freshly visible/inferred — clearing suggestion");
            std::thread::sleep(std::time::Duration::from_millis(16));
            continue;
        }

        // === Detect a decision-relevant state change ===
        // This analyzes the normalized current game state, not just the piece type.
        let state_signature = ai::game_state_signature(&game_state);
        let is_new_state = locked_signature != Some(state_signature);

        if is_new_state {
            locked_signature = Some(state_signature);
            *state.current_suggestion.lock().unwrap() = None;

            if let Some(piece_color) = game_state.current_piece {
                if let Some(cached_placement) = prefetch_cache.remove(&piece_color) {
                    debug!("Prefetch cache hit for {:?} — instant display", piece_color);
                    *state.current_suggestion.lock().unwrap() = Some(ai::AiSuggestion {
                        best: cached_placement.clone(),
                        best_action: PlacementAction::Direct,
                        direct: cached_placement,
                        hold_option: None,
                    });
                }
            }

            // Submit primary computation with the current board + hold/queue context.
            ai_engine.submit(&game_state);
            waiting_for_move = true;
            waiting_since = Some(std::time::Instant::now());
            debug!(
                "Decision state changed ({:?}, sig={state_signature:016x}) — submitting AI request",
                game_state.current_piece,
            );
        }

        let elapsed = frame_start.elapsed();
        if elapsed < target_frame_time {
            std::thread::sleep(target_frame_time - elapsed);
        }
    }
}

fn cell_color_name(c: vision::CellColor) -> &'static str {
    match c {
        vision::CellColor::I => "I",
        vision::CellColor::O => "O",
        vision::CellColor::T => "T",
        vision::CellColor::S => "S",
        vision::CellColor::Z => "Z",
        vision::CellColor::J => "J",
        vision::CellColor::L => "L",
        _ => "?",
    }
}

/// Map a CellColor to an egui RGBA color for the control panel display.
fn piece_panel_color(piece: vision::CellColor) -> eframe::egui::Color32 {
    use eframe::egui::Color32;
    match piece {
        vision::CellColor::I => Color32::from_rgb(0, 220, 220),
        vision::CellColor::O => Color32::from_rgb(220, 220, 0),
        vision::CellColor::T => Color32::from_rgb(160, 0, 220),
        vision::CellColor::S => Color32::from_rgb(0, 220, 0),
        vision::CellColor::Z => Color32::from_rgb(220, 0, 0),
        vision::CellColor::J => Color32::from_rgb(0, 0, 220),
        vision::CellColor::L => Color32::from_rgb(220, 130, 0),
        _ => Color32::from_rgb(180, 180, 180),
    }
}

struct BotApp {
    state: Arc<BotState>,
}

impl eframe::App for BotApp {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));

        let enabled = self.state.enabled.load(Ordering::Relaxed);
        let paused = self.state.paused.load(Ordering::Relaxed);
        let status = self.state.status_text.lock().unwrap().clone();
        let suggestion = self.state.current_suggestion.lock().unwrap().clone();
        let conf_pct = self.state.vision_confidence_pct.load(Ordering::Relaxed);

        // === Control panel ===
        eframe::egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("TETR.IO ESP");
            ui.separator();

            ui.horizontal(|ui| {
                ui.label("Status:");
                let (color, text) = if !enabled {
                    (eframe::egui::Color32::from_rgb(180, 60, 60), &status)
                } else if paused {
                    (eframe::egui::Color32::from_rgb(200, 180, 50), &status)
                } else {
                    (eframe::egui::Color32::from_rgb(60, 180, 60), &status)
                };
                ui.colored_label(color, eframe::egui::RichText::new(text).size(18.0).strong());
            });

            // Vision confidence indicator (only shown while running)
            if enabled && !paused {
                ui.horizontal(|ui| {
                    ui.label("Vision:");
                    let (conf_color, conf_text) = if conf_pct >= 80 {
                        (
                            eframe::egui::Color32::from_rgb(60, 180, 60),
                            format!("{conf_pct}% OK"),
                        )
                    } else if conf_pct >= 60 {
                        (
                            eframe::egui::Color32::from_rgb(220, 180, 50),
                            format!("{conf_pct}% LOW"),
                        )
                    } else {
                        (
                            eframe::egui::Color32::from_rgb(220, 60, 60),
                            format!("{conf_pct}% BAD — CHECK CALIBRATION"),
                        )
                    };
                    ui.colored_label(conf_color, eframe::egui::RichText::new(conf_text).strong());
                });
            }

            ui.add_space(8.0);

            // Show current recommendation info
            if let Some(ref sg) = suggestion {
                ui.horizontal(|ui| {
                    ui.label("Best:");
                    let action = match sg.best_action {
                        PlacementAction::Direct => "Direct",
                        PlacementAction::Hold => "Hold",
                    };
                    let color = piece_panel_color(sg.best.piece_color);
                    let name = cell_color_name(sg.best.piece_color);
                    ui.label(action);
                    ui.colored_label(color, eframe::egui::RichText::new(name).size(18.0).strong());
                });
            } else if enabled && !paused {
                ui.label("Thinking...");
            }

            ui.add_space(12.0);

            ui.horizontal(|ui| {
                if ui
                    .button(if enabled { "Stop (F9)" } else { "Start (F9)" })
                    .clicked()
                {
                    let was = self.state.enabled.load(Ordering::Relaxed);
                    self.state.enabled.store(!was, Ordering::Relaxed);
                    if was {
                        self.state.paused.store(false, Ordering::Relaxed);
                        *self.state.current_suggestion.lock().unwrap() = None;
                        self.state.set_status("Stopped");
                    } else {
                        self.state.set_status("Running");
                    }
                }

                if enabled {
                    if ui
                        .button(if paused {
                            "Resume (F10)"
                        } else {
                            "Pause (F10)"
                        })
                        .clicked()
                    {
                        let was = self.state.paused.load(Ordering::Relaxed);
                        self.state.paused.store(!was, Ordering::Relaxed);
                        if was {
                            self.state.set_status("Running");
                        } else {
                            self.state.set_status("Paused");
                        }
                    }
                }
            });

            ui.add_space(12.0);
            ui.separator();

            ui.label(eframe::egui::RichText::new("Hotkeys").size(14.0).strong());
            eframe::egui::Grid::new("hotkeys")
                .num_columns(2)
                .spacing([20.0, 4.0])
                .show(ui, |ui| {
                    ui.label("F9");
                    ui.label("Start / Stop");
                    ui.end_row();
                    ui.label("F10");
                    ui.label("Pause / Resume");
                    ui.end_row();
                });
        });
    }
}

fn main() -> Result<()> {
    // Log to both stderr and a file so we can review after the fact
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let log_file = std::fs::File::create("bot.log").expect("Failed to create bot.log");

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::sync::Mutex::new(log_file))
        .with_ansi(false);

    let stderr_layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);

    let filter = tracing_subscriber::EnvFilter::from_default_env()
        .add_directive("tetris_bot=debug".parse()?);

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .init();

    info!("TETR.IO ESP starting up...");

    let cfg = config::BotConfig::load("config.toml")?;
    info!(
        "Config loaded: capture region {}x{} at ({}, {})",
        cfg.capture.width, cfg.capture.height, cfg.capture.x, cfg.capture.y
    );

    let overlay_enabled = cfg.overlay.enabled;
    let overlay_params = if overlay_enabled {
        // Capture/vision coordinates are display pixels with top-left origin; NSWindow
        // coordinates are logical points with bottom-left origin.
        let display = CGDisplay::main();
        let display_bounds = display.bounds();
        let scale_x = display.pixels_wide() as f64 / display_bounds.size.width;
        let scale_y = display.pixels_high() as f64 / display_bounds.size.height;
        let board_screen_x = (cfg.capture.x + cfg.vision.board_x) as f64 / scale_x;
        let board_screen_y = display_bounds.size.height
            - (cfg.capture.y + cfg.vision.board_y + cfg.vision.cell_size * 20) as f64 / scale_y;
        let cell_size = cfg.vision.cell_size as f64 / scale_y;
        Some((
            board_screen_x,
            board_screen_y,
            cell_size,
            cfg.overlay.ghost_opacity,
        ))
    } else {
        None
    };

    let state = Arc::new(BotState::new());

    // Let the Chrome extension use the same Rust Cold Clear wrapper instead of
    // a browser-side heuristic.
    extension_api::spawn(cfg.ai.clone());

    // Spawn bot thread (capture + AI).
    let state_bot = Arc::clone(&state);
    std::thread::spawn(move || {
        run_bot(state_bot, cfg);
    });

    if let Some((board_screen_x, board_screen_y, cell_size, ghost_opacity)) = overlay_params {
        warn!(
            "Native overlay is disabled on macOS for now because NSWindow must be created on the main thread; the Chrome extension overlay is still active"
        );
        let _ = (board_screen_x, board_screen_y, cell_size, ghost_opacity);
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([320.0, 260.0])
            .with_always_on_top(),
        ..Default::default()
    };

    eframe::run_native(
        "TETR.IO ESP",
        options,
        Box::new(move |_cc| Ok(Box::new(BotApp { state }))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))?;

    Ok(())
}
