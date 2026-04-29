//! AI module wrapping Cold Clear for move computation.
//!
//! For each move request, we create a fresh Cold Clear interface initialized
//! with the actual board state from screen capture. This ensures Cold Clear's
//! internal state always matches reality — critical when using vision-based input.
//!
//! Returns an `AiSuggestion` with Cold Clear's chosen placement plus optional
//! direct/hold comparison data for UI/debugging.

use crate::config::AiConfig;
use crate::vision::{CellColor, GameState};
use anyhow::{Context, Result};
use libtetris::{Board, MovementMode, Piece};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Maximum number of next pieces to feed Cold Clear.
/// Cold Clear uses internal ArrayVecs with limited capacity; feeding too many pieces
/// (especially with speculate=true) can cause a panic.
const MAX_NEXT_PIECES: usize = 5;
const COLD_CLEAR_POLL_TIMEOUT: Duration = Duration::from_millis(3_500);

/// A single recommended placement (position + piece color).
#[derive(Debug, Clone)]
pub struct OverlayPlacement {
    /// 4 cell positions in vision coords: (col 0-9, row 0-19 where row 0 = top).
    pub cells: [(i32, i32); 4],
    /// Piece color (for ghost tinting).
    pub piece_color: CellColor,
}

/// Whether the recommended placement should be played directly or after hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementAction {
    Direct,
    Hold,
}

/// Both placement options for the overlay: direct and hold.
#[derive(Debug, Clone)]
pub struct AiSuggestion {
    /// Primary placement used by UI paths; original wrapper logic mirrors direct.
    pub best: OverlayPlacement,
    /// Input action needed for `best`.
    pub best_action: PlacementAction,
    /// Best placement for the current piece (no hold).
    pub direct: OverlayPlacement,
    /// Best placement if the user holds first (None if hold is locked or unknown).
    pub hold_option: Option<OverlayPlacement>,
}

fn piece_name(color: CellColor) -> Option<&'static str> {
    match color {
        CellColor::I => Some("I"),
        CellColor::O => Some("O"),
        CellColor::T => Some("T"),
        CellColor::S => Some("S"),
        CellColor::Z => Some("Z"),
        CellColor::J => Some("J"),
        CellColor::L => Some("L"),
        CellColor::Empty => Some("_"),
        CellColor::Garbage => Some("G"),
    }
}

fn color_to_piece(color: CellColor) -> Option<Piece> {
    match color {
        CellColor::I => Some(Piece::I),
        CellColor::O => Some(Piece::O),
        CellColor::T => Some(Piece::T),
        CellColor::S => Some(Piece::S),
        CellColor::Z => Some(Piece::Z),
        CellColor::J => Some(Piece::J),
        CellColor::L => Some(Piece::L),
        _ => None,
    }
}

fn piece_to_color(piece: Piece) -> CellColor {
    match piece {
        Piece::I => CellColor::I,
        Piece::O => CellColor::O,
        Piece::T => CellColor::T,
        Piece::S => CellColor::S,
        Piece::Z => CellColor::Z,
        Piece::J => CellColor::J,
        Piece::L => CellColor::L,
    }
}

/// Build a Cold Clear compatible field from vision board data.
/// Uses the current piece type to find and exclude the falling piece. The
/// matcher accepts every tetromino rotation and also accepts pieces whose
/// upper cells are still above the visible 20-row board.
fn build_field_from_vision(
    board: &[[CellColor; 10]; 20],
    current_piece: Option<CellColor>,
) -> [[bool; 10]; 40] {
    occupied_cells_from_vision(board, current_piece).0
}

fn occupied_cells_from_vision(
    board: &[[CellColor; 10]; 20],
    current_piece: Option<CellColor>,
) -> ([[bool; 10]; 40], Vec<(usize, usize)>) {
    // Find cells belonging to the visible part of the falling piece.
    let falling_cells = find_falling_piece_cells(board, current_piece);

    let mut field = [[false; 10]; 40];
    for vision_row in 0..20usize {
        let lt_row = 19 - vision_row;
        for col in 0..10usize {
            let cell = board[vision_row][col];
            if cell == CellColor::Empty {
                continue;
            }
            // Skip cells identified as the falling piece.
            if falling_cells.contains(&(vision_row, col)) {
                continue;
            }
            field[lt_row][col] = true;
        }
    }
    (field, falling_cells)
}

/// Stable signature for the decision-relevant game state.
///
/// The visible falling piece is removed before hashing so normal left/right
/// movement does not cause a flood of new AI requests, while changed stack,
/// hold, queue, garbage, or repeated same-piece spawns still trigger a refresh.
pub fn game_state_signature(state: &GameState) -> u64 {
    let field = build_field_from_vision(&state.board, state.current_piece);
    let mut hasher = DefaultHasher::new();
    field.hash(&mut hasher);
    state.current_piece.hash(&mut hasher);
    state.hold_piece.hash(&mut hasher);
    state.hold_available.hash(&mut hasher);
    state.next_queue.hash(&mut hasher);
    state.incoming_garbage.hash(&mut hasher);
    state.is_active.hash(&mut hasher);
    hasher.finish()
}

/// Find the visible cells belonging to the falling piece.
///
/// Pieces can spawn with some cells above row 0, so the visible part may be
/// fewer than four cells. We generate all legal rotations/translations for the
/// current piece, allow rows < 0, and pick the topmost visible match.
fn find_falling_piece_cells(
    board: &[[CellColor; 10]; 20],
    current_piece: Option<CellColor>,
) -> Vec<(usize, usize)> {
    let color = match current_piece {
        Some(c) if c != CellColor::Empty && c != CellColor::Garbage => c,
        _ => return Vec::new(),
    };
    let piece = match color_to_piece(color) {
        Some(piece) => piece,
        None => return Vec::new(),
    };

    let mut best: Option<Vec<(usize, usize)>> = None;

    for rotation in piece_rotations(piece) {
        for anchor_row in -4..20 {
            for anchor_col in -4..10 {
                let mut visible = Vec::with_capacity(4);
                let mut out_of_bounds = false;

                for &(dx, dy) in rotation {
                    let col = anchor_col + dx;
                    let row = anchor_row + dy;

                    // TETR.IO can spawn above the visible board, but pieces are
                    // never legally outside the left/right walls.
                    if !(0..10).contains(&col) || row >= 20 {
                        out_of_bounds = true;
                        break;
                    }
                    if row >= 0 {
                        visible.push((row as usize, col as usize));
                    }
                }

                if out_of_bounds || visible.is_empty() {
                    continue;
                }
                if visible.iter().map(|&(row, _)| row).min().unwrap_or(20) > 3 {
                    continue;
                }
                if !visible.iter().all(|&(row, col)| board[row][col] == color) {
                    continue;
                }

                match &best {
                    None => best = Some(visible),
                    Some(existing) if falling_match_is_better(&visible, existing) => {
                        best = Some(visible);
                    }
                    _ => {}
                }
            }
        }
    }

    best.unwrap_or_default()
}

fn falling_match_is_better(candidate: &[(usize, usize)], current: &[(usize, usize)]) -> bool {
    let candidate_key = falling_match_key(candidate);
    let current_key = falling_match_key(current);

    // Prefer the topmost match first because the active piece is the one
    // entering from spawn; it may have fewer than four visible cells while
    // locked cells of the same color lower down form a complete tetromino.
    candidate_key < current_key
}

fn falling_match_key(cells: &[(usize, usize)]) -> (usize, usize, usize, usize) {
    let min_row = cells.iter().map(|&(row, _)| row).min().unwrap_or(20);
    let max_row = cells.iter().map(|&(row, _)| row).max().unwrap_or(20);
    let min_col = cells.iter().map(|&(_, col)| col).min().unwrap_or(10);
    (
        min_row,
        4usize.saturating_sub(cells.len()),
        max_row,
        min_col,
    )
}

fn piece_rotations(piece: Piece) -> &'static [[(i32, i32); 4]] {
    match piece {
        Piece::I => &[
            [(0, 1), (1, 1), (2, 1), (3, 1)],
            [(2, 0), (2, 1), (2, 2), (2, 3)],
        ],
        Piece::O => &[[(1, 0), (2, 0), (1, 1), (2, 1)]],
        Piece::T => &[
            [(1, 0), (0, 1), (1, 1), (2, 1)],
            [(1, 0), (1, 1), (2, 1), (1, 2)],
            [(0, 1), (1, 1), (2, 1), (1, 2)],
            [(1, 0), (0, 1), (1, 1), (1, 2)],
        ],
        Piece::S => &[
            [(1, 0), (2, 0), (0, 1), (1, 1)],
            [(1, 0), (1, 1), (2, 1), (2, 2)],
        ],
        Piece::Z => &[
            [(0, 0), (1, 0), (1, 1), (2, 1)],
            [(2, 0), (1, 1), (2, 1), (1, 2)],
        ],
        Piece::J => &[
            [(0, 0), (0, 1), (1, 1), (2, 1)],
            [(1, 0), (2, 0), (1, 1), (1, 2)],
            [(0, 1), (1, 1), (2, 1), (2, 2)],
            [(1, 0), (1, 1), (0, 2), (1, 2)],
        ],
        Piece::L => &[
            [(2, 0), (0, 1), (1, 1), (2, 1)],
            [(1, 0), (1, 1), (1, 2), (2, 2)],
            [(0, 1), (1, 1), (2, 1), (0, 2)],
            [(0, 0), (1, 0), (1, 1), (1, 2)],
        ],
    }
}

/// Message sent from main loop -> AI thread.
struct AiRequest {
    state: GameState,
}

fn tuned_weights(playstyle: &str) -> cold_clear::evaluation::Standard {
    let mut w = cold_clear::evaluation::Standard::default();

    match playstyle {
        "fast" => cold_clear::evaluation::Standard::fast_config(),
        "aggressive" => {
            w.back_to_back = 110;
            w.b2b_clear = 180;
            w.clear4 = 620;
            w.tspin1 = 180;
            w.tspin2 = 650;
            w.tspin3 = 950;
            w.combo_garbage = 190;
            w.well_depth = 85;
            w.max_well_depth = 18;
            w.clear1 = -170;
            w.clear2 = -90;
            w.clear3 = -40;
            w
        }
        "technical" | "b2b" => {
            w.back_to_back = 180;
            w.b2b_clear = 260;
            w.clear4 = 760;
            w.tspin1 = 260;
            w.tspin2 = 920;
            w.tspin3 = 1250;
            w.mini_tspin1 = 20;
            w.mini_tspin2 = 180;
            w.tslot = [30, 260, 430, 700];
            w.wasted_t = -380;
            w.clear1 = -240;
            w.clear2 = -130;
            w.clear3 = -60;
            w.combo_garbage = 120;
            w.well_depth = 90;
            w.max_well_depth = 18;
            w.height = -45;
            w.cavity_cells = -210;
            w.overhang_cells = -38;
            w.sub_name = Some("B2B/T-spin biased".into());
            w
        }
        "tspin" => {
            w.back_to_back = 170;
            w.b2b_clear = 230;
            w.tspin1 = 320;
            w.tspin2 = 1050;
            w.tspin3 = 1400;
            w.mini_tspin1 = 40;
            w.mini_tspin2 = 240;
            w.tslot = [40, 330, 560, 850];
            w.wasted_t = -520;
            w.clear4 = 520;
            w.clear1 = -260;
            w.clear2 = -120;
            w.clear3 = -40;
            w.cavity_cells = -230;
            w.overhang_cells = -42;
            w.sub_name = Some("T-spin biased".into());
            w
        }
        "defensive" => {
            w.height = -70;
            w.cavity_cells = -280;
            w.cavity_cells_sq = -8;
            w.overhang_cells = -70;
            w.overhang_cells_sq = -5;
            w.top_half = -240;
            w.top_quarter = -680;
            w.back_to_back = 75;
            w.clear4 = 460;
            w.tspin2 = 500;
            w
        }
        _ => w,
    }
}

/// Non-blocking AI engine. The main loop sends game states and polls for suggestions.
pub struct AiEngine {
    req_tx: mpsc::Sender<AiRequest>,
    resp_rx: mpsc::Receiver<AiSuggestion>,
    /// Pre-computed placements for upcoming queue pieces (piece color → direct placement).
    prefetch_rx: mpsc::Receiver<(CellColor, OverlayPlacement)>,
    cancel: Arc<AtomicBool>,
    options: cold_clear::Options,
    weights: cold_clear::evaluation::Standard,
}

#[derive(Clone)]
pub struct ColdClearPlanner {
    options: cold_clear::Options,
    weights: cold_clear::evaluation::Standard,
}

impl ColdClearPlanner {
    pub fn new(cfg: &AiConfig) -> Self {
        let (options, _mode) = cold_clear_options(cfg);
        let weights = tuned_weights(&cfg.playstyle);
        Self { options, weights }
    }

    pub fn suggest(&self, state: &GameState) -> Option<AiSuggestion> {
        let cancel = AtomicBool::new(false);
        compute_suggestion(state, &self.options, &self.weights, &cancel)
    }

    pub fn prefetch(&self, state: &GameState) -> Vec<(CellColor, OverlayPlacement)> {
        let cancel = AtomicBool::new(false);
        compute_prefetch(state, &self.options, &self.weights, &cancel)
    }
}

fn cold_clear_options(cfg: &AiConfig) -> (cold_clear::Options, MovementMode) {
    let mode = match cfg.movement_mode.as_str() {
        "zero_g" => MovementMode::ZeroG,
        "zero_g_complete" => MovementMode::ZeroGComplete,
        "twenty_g" => MovementMode::TwentyG,
        _ => MovementMode::HardDropOnly,
    };

    let options = cold_clear::Options {
        max_nodes: cfg.max_nodes,
        min_nodes: cfg.min_nodes,
        threads: if cfg.threads == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get().saturating_sub(1).max(1) as u32)
                .unwrap_or(1)
        } else {
            cfg.threads
        },
        use_hold: true,
        speculate: true,
        mode,
        ..Default::default()
    };

    (options, mode)
}

impl AiEngine {
    pub fn new(cfg: &AiConfig) -> Result<Self> {
        let (options, mode) = cold_clear_options(cfg);
        let weights = tuned_weights(&cfg.playstyle);

        tracing::info!(
            "Cold Clear AI initialized (playstyle: {}, max_nodes: {}, threads: {}, mode: {:?})",
            cfg.playstyle,
            cfg.max_nodes,
            options.threads,
            mode
        );

        let cancel = Arc::new(AtomicBool::new(false));
        let (req_tx, req_rx) = mpsc::channel::<AiRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<AiSuggestion>();
        let (prefetch_tx, prefetch_rx) = mpsc::channel::<(CellColor, OverlayPlacement)>();

        let opts = options.clone();
        let wts = weights.clone();
        let cancel_flag = Arc::clone(&cancel);

        std::thread::Builder::new()
            .name("ai-worker".into())
            .spawn(move || {
                ai_worker(opts, wts, req_rx, resp_tx, prefetch_tx, cancel_flag);
            })
            .context("Failed to spawn AI worker thread")?;

        Ok(Self {
            req_tx,
            resp_rx,
            prefetch_rx,
            cancel,
            options,
            weights,
        })
    }

    /// Kill the current worker and spawn a fresh one.
    /// Call this when the bot is re-enabled to avoid stale blocked state.
    pub fn reset(&mut self) -> Result<()> {
        // Signal old worker to stop, then drop its sender so it exits.
        self.cancel.store(true, Ordering::Relaxed);

        let cancel = Arc::new(AtomicBool::new(false));
        let (req_tx, req_rx) = mpsc::channel::<AiRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<AiSuggestion>();
        let (prefetch_tx, prefetch_rx) = mpsc::channel::<(CellColor, OverlayPlacement)>();

        let opts = self.options.clone();
        let wts = self.weights.clone();
        let cancel_flag = Arc::clone(&cancel);

        std::thread::Builder::new()
            .name("ai-worker".into())
            .spawn(move || {
                ai_worker(opts, wts, req_rx, resp_tx, prefetch_tx, cancel_flag);
            })
            .context("Failed to spawn AI worker thread")?;

        self.req_tx = req_tx;
        self.resp_rx = resp_rx;
        self.prefetch_rx = prefetch_rx;
        self.cancel = cancel;

        tracing::info!("AI engine reset — fresh worker spawned");
        Ok(())
    }

    /// Submit a game state for AI processing. Returns immediately.
    pub fn submit(&mut self, state: &GameState) {
        let _ = self.req_tx.send(AiRequest {
            state: state.clone(),
        });
    }

    /// Poll for a completed primary suggestion. Non-blocking.
    pub fn poll_move(&mut self) -> Option<AiSuggestion> {
        self.resp_rx.try_recv().ok()
    }

    /// Drain all completed prefetch results. Returns (piece_color, direct_placement) pairs.
    /// Call every frame to populate the prefetch cache.
    pub fn drain_prefetch(&mut self) -> Vec<(CellColor, OverlayPlacement)> {
        let mut out = Vec::new();
        while let Ok(pair) = self.prefetch_rx.try_recv() {
            out.push(pair);
        }
        out
    }
}

fn placement_overlaps_field(field: &[[bool; 10]; 40], placement: &OverlayPlacement) -> bool {
    placement.cells.iter().any(|&(col, row)| {
        (0..10).contains(&col) && (0..20).contains(&row) && field[(19 - row) as usize][col as usize]
    })
}

fn placement_overlaps_vision_board(
    vision_board: &[[CellColor; 10]; 20],
    falling_cells: &[(usize, usize)],
    placement: &OverlayPlacement,
) -> bool {
    placement.cells.iter().any(|&(col, row)| {
        if !(0..10).contains(&col) || !(0..20).contains(&row) {
            return false;
        }
        let row = row as usize;
        let col = col as usize;
        vision_board[row][col] != CellColor::Empty && !falling_cells.contains(&(row, col))
    })
}

fn placement_overlaps_occupied_state(
    field: &[[bool; 10]; 40],
    vision_board: &[[CellColor; 10]; 20],
    falling_cells: &[(usize, usize)],
    placement: &OverlayPlacement,
) -> bool {
    placement_overlaps_field(field, placement)
        || placement_overlaps_vision_board(vision_board, falling_cells, placement)
}

fn preexisting_full_rows(field: &[[bool; 10]; 40]) -> Vec<usize> {
    field
        .iter()
        .enumerate()
        .filter_map(|(row, cells)| cells.iter().all(|&cell| cell).then_some(row))
        .collect()
}

struct ComputedPlacement {
    placement: OverlayPlacement,
    hold: bool,
}

fn sequence_matches_fresh_bag(sequence: &[Piece]) -> bool {
    let mut board = Board::<u16>::new();
    for &piece in sequence {
        if !board.bag.contains(piece) {
            return false;
        }
        board.add_next_piece(piece);
    }
    true
}

fn compute_placement_result(
    board: &Board,
    piece: Piece,
    next_queue: &[Piece],
    garbage: u32,
    options: &cold_clear::Options,
    weights: &cold_clear::evaluation::Standard,
    cancel: &AtomicBool,
) -> Option<ComputedPlacement> {
    // Limit queue size to avoid ArrayVec capacity overflow inside Cold Clear
    let capped_queue: Vec<Piece> = next_queue.iter().copied().take(MAX_NEXT_PIECES).collect();
    let known_sequence: Vec<Piece> = std::iter::once(piece)
        .chain(capped_queue.iter().copied())
        .collect();

    // Cold Clear's speculative search assumes every added known piece is
    // compatible with its internal 7-bag. Vision can briefly report duplicate or
    // otherwise impossible preview queues, so disable speculation for those
    // frames instead of letting the worker thread panic.
    let board_clone = board.clone();
    let mut opts = options.clone();
    if opts.speculate && !sequence_matches_fresh_bag(&known_sequence) {
        tracing::warn!(
            "Cold Clear queue is not 7-bag-consistent; disabling speculation for this request: {:?}",
            known_sequence
        );
        opts.speculate = false;
    }
    let wts = weights.clone();

    // Wrap in catch_unwind to survive panics on this thread. Cold Clear also
    // owns worker threads; invalid inputs are sanitized above so those do not
    // trip thread-local panics that catch_unwind cannot intercept here.
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        let interface = cold_clear::Interface::launch(board_clone, opts, wts, None);

        interface.add_next_piece(piece);
        for &p in &capped_queue {
            interface.add_next_piece(p);
        }
        interface.suggest_next_move(garbage);

        // Poll instead of blocking — allows cancellation.
        let started = Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if started.elapsed() > COLD_CLEAR_POLL_TIMEOUT {
                tracing::warn!("Cold Clear move search timed out");
                return None;
            }
            match interface.poll_next_move() {
                Ok((mv, _info)) => {
                    let cells_lt = mv.expected_location.cells();
                    let cells_vision = cells_lt.map(|(col, row_lt)| (col, 19 - row_lt));
                    let placed_piece = mv.expected_location.kind.0;
                    return Some(ComputedPlacement {
                        placement: OverlayPlacement {
                            cells: cells_vision,
                            piece_color: piece_to_color(placed_piece),
                        },
                        hold: mv.hold,
                    });
                }
                Err(cold_clear::BotPollState::Waiting) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(cold_clear::BotPollState::Dead) => {
                    return None;
                }
            }
        }
    }));

    match result {
        Ok(placement) => placement,
        Err(e) => {
            let msg = if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else {
                "unknown panic".to_string()
            };
            tracing::error!("Cold Clear panicked: {msg}");
            None
        }
    }
}

/// Compute the best placement for a given piece on a given board using Cold Clear.
/// Returns None if cancelled, Cold Clear finds no valid move, or Cold Clear panics.
fn compute_placement(
    board: &Board,
    piece: Piece,
    next_queue: &[Piece],
    garbage: u32,
    options: &cold_clear::Options,
    weights: &cold_clear::evaluation::Standard,
    cancel: &AtomicBool,
) -> Option<OverlayPlacement> {
    compute_placement_result(board, piece, next_queue, garbage, options, weights, cancel)
        .map(|result| result.placement)
}

fn hold_candidate_piece(state: &GameState, next_pieces: &[Piece]) -> Option<(Piece, Vec<Piece>)> {
    if !state.hold_available {
        return None;
    }

    if let Some(hold_piece) = state.hold_piece.and_then(color_to_piece) {
        return Some((hold_piece, next_pieces.to_vec()));
    }

    let (&next_piece, rest) = next_pieces.split_first()?;
    Some((next_piece, rest.to_vec()))
}

pub fn compute_suggestion(
    state: &GameState,
    options: &cold_clear::Options,
    weights: &cold_clear::evaluation::Standard,
    cancel: &AtomicBool,
) -> Option<AiSuggestion> {
    let (field, falling_cells) = occupied_cells_from_vision(&state.board, state.current_piece);
    let full_rows = preexisting_full_rows(&field);
    if !full_rows.is_empty() {
        tracing::warn!(
            "Vision produced pre-filled full rows {:?}; skipping Cold Clear request",
            full_rows
        );
        return None;
    }

    let mut board = Board::new();
    board.set_field(field);

    let next_pieces: Vec<Piece> = state
        .next_queue
        .iter()
        .filter_map(|c| color_to_piece(*c))
        .collect();

    let current_piece = state.current_piece.and_then(color_to_piece)?;
    let garbage = state.incoming_garbage;

    let direct_options = cold_clear::Options {
        use_hold: false,
        speculate: true,
        ..options.clone()
    };
    let direct = compute_placement(
        &board,
        current_piece,
        &next_pieces,
        garbage,
        &direct_options,
        weights,
        cancel,
    )?;

    if placement_overlaps_occupied_state(&field, &state.board, &falling_cells, &direct) {
        tracing::warn!(
            "Cold Clear chosen move overlaps occupied field; dropping suggestion: {:?}",
            direct.cells
        );
        return None;
    }

    let hold_option = hold_candidate_piece(state, &next_pieces)
        .and_then(|(hold_piece, hold_next_pieces)| {
            compute_placement(
                &board,
                hold_piece,
                &hold_next_pieces,
                garbage,
                &direct_options,
                weights,
                cancel,
            )
        })
        .filter(|placement| {
            !placement_overlaps_occupied_state(&field, &state.board, &falling_cells, placement)
        });

    let best_candidate =
        if state.hold_available && (state.hold_piece.is_some() || !next_pieces.is_empty()) {
            let mut hold_board = board.clone();
            hold_board.hold_piece = state.hold_piece.and_then(color_to_piece);
            let hold_options = cold_clear::Options {
                use_hold: true,
                speculate: true,
                ..options.clone()
            };

            compute_placement_result(
                &hold_board,
                current_piece,
                &next_pieces,
                garbage,
                &hold_options,
                weights,
                cancel,
            )
            .filter(|candidate| {
                !placement_overlaps_occupied_state(
                    &field,
                    &state.board,
                    &falling_cells,
                    &candidate.placement,
                )
            })
        } else {
            None
        };

    let (best, best_action) = match best_candidate {
        Some(candidate) if candidate.hold => (candidate.placement, PlacementAction::Hold),
        Some(_) | None => (direct.clone(), PlacementAction::Direct),
    };

    Some(AiSuggestion {
        best,
        best_action,
        direct,
        hold_option,
    })
}

pub fn compute_prefetch(
    state: &GameState,
    options: &cold_clear::Options,
    weights: &cold_clear::evaluation::Standard,
    cancel: &AtomicBool,
) -> Vec<(CellColor, OverlayPlacement)> {
    let (field, falling_cells) = occupied_cells_from_vision(&state.board, state.current_piece);
    if !preexisting_full_rows(&field).is_empty() {
        return Vec::new();
    }

    let mut board = Board::new();
    board.set_field(field);

    let next_pieces: Vec<Piece> = state
        .next_queue
        .iter()
        .filter_map(|c| color_to_piece(*c))
        .collect();
    let garbage = state.incoming_garbage;
    let direct_options = cold_clear::Options {
        use_hold: false,
        speculate: true,
        ..options.clone()
    };

    let mut out = Vec::new();
    for i in 0..next_pieces.len().min(3) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let piece = next_pieces[i];
        let pf_next: Vec<Piece> = next_pieces.iter().skip(i + 1).copied().collect();
        let Some(placement) = compute_placement(
            &board,
            piece,
            &pf_next,
            garbage,
            &direct_options,
            weights,
            cancel,
        ) else {
            continue;
        };

        if !placement_overlaps_occupied_state(&field, &state.board, &falling_cells, &placement) {
            out.push((piece_to_color(piece), placement));
        }
    }

    out
}

/// Background worker: receives game states, computes primary result immediately,
/// then prefetches placements for upcoming queue pieces in the background.
fn ai_worker(
    options: cold_clear::Options,
    weights: cold_clear::evaluation::Standard,
    rx: mpsc::Receiver<AiRequest>,
    resp_tx: mpsc::Sender<AiSuggestion>,
    prefetch_tx: mpsc::Sender<(CellColor, OverlayPlacement)>,
    cancel: Arc<AtomicBool>,
) {
    // Stash a new request that arrived while we were prefetching.
    let mut pending: Option<AiRequest> = None;

    loop {
        // Get next request — either one stashed during prefetch, or wait on channel.
        let req = if let Some(p) = pending.take() {
            p
        } else {
            match rx.recv() {
                Ok(r) => r,
                Err(_) => break,
            }
        };

        // Drain to latest primary request (skip stale ones)
        let mut latest = req;
        while let Ok(newer) = rx.try_recv() {
            latest = newer;
        }

        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let state = latest.state.clone();

        // Build board field from vision data (exclude only verified falling cells).
        let field = build_field_from_vision(&state.board, state.current_piece);

        let next_names: Vec<&str> = state
            .next_queue
            .iter()
            .filter_map(|c| piece_name(*c))
            .collect();
        let filled: usize = field.iter().flatten().filter(|&&c| c).count();
        tracing::info!(
            "AI request: current={} hold={} hold_available={} next=[{}] field_cells={}",
            state
                .current_piece
                .map_or("None", |c| piece_name(c).unwrap_or("?")),
            state
                .hold_piece
                .map_or("None", |c| piece_name(c).unwrap_or("?")),
            state.hold_available,
            next_names.join(","),
            filled,
        );

        let next_pieces: Vec<Piece> = state
            .next_queue
            .iter()
            .filter_map(|c| color_to_piece(*c))
            .collect();

        let suggestion = match compute_suggestion(&state, &options, &weights, &cancel) {
            Some(suggestion) => suggestion,
            None => {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                tracing::warn!("Cold Clear returned no move");
                continue;
            }
        };

        tracing::debug!(
            "Direct placement: piece={:?} cells={:?}",
            suggestion.direct.piece_color,
            suggestion.direct.cells
        );

        if cancel.load(Ordering::Relaxed) {
            break;
        }

        // Send primary result immediately so overlay can display it right away.
        let _ = resp_tx.send(suggestion);
        tracing::info!("Primary suggestion sent");

        // === 3. Prefetch for next queue pieces ===
        // Same as the original wrapper: compute direct placements for a few
        // upcoming queue pieces using the current locked board approximation.
        let mut board = Board::new();
        board.set_field(field);
        let garbage = state.incoming_garbage;
        let prefetch_options = cold_clear::Options {
            use_hold: false,
            speculate: true,
            ..options.clone()
        };

        for i in 0..next_pieces.len().min(3) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(new_req) = rx.try_recv() {
                pending = Some(new_req);
                break;
            }

            let pf_piece = next_pieces[i];
            let pf_next: Vec<Piece> = next_pieces.iter().skip(i + 1).copied().collect();

            if let Some(placement) = compute_placement(
                &board,
                pf_piece,
                &pf_next,
                garbage,
                &prefetch_options,
                &weights,
                &cancel,
            ) {
                tracing::debug!(
                    "Prefetch[{i}]: piece={:?} cells={:?}",
                    placement.piece_color,
                    placement.cells
                );
                let _ = prefetch_tx.send((piece_to_color(pf_piece), placement));
            }
        }
    }
    tracing::info!("AI worker exiting");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_board() -> [[CellColor; 10]; 20] {
        [[CellColor::Empty; 10]; 20]
    }

    #[test]
    fn finds_piece_with_cells_above_visible_board() {
        let mut board = empty_board();
        board[0][4] = CellColor::I;
        board[1][4] = CellColor::I;

        let mut cells = find_falling_piece_cells(&board, Some(CellColor::I));
        cells.sort_unstable();

        assert_eq!(cells, vec![(0, 4), (1, 4)]);
    }

    #[test]
    fn topmost_partial_spawn_wins_over_complete_lower_shape() {
        let mut board = empty_board();
        board[0][4] = CellColor::I;
        board[1][4] = CellColor::I;

        for col in 2..6 {
            board[10][col] = CellColor::I;
        }

        let mut cells = find_falling_piece_cells(&board, Some(CellColor::I));
        cells.sort_unstable();

        assert_eq!(cells, vec![(0, 4), (1, 4)]);
    }

    #[test]
    fn finds_rotated_t_piece() {
        let mut board = empty_board();
        board[2][5] = CellColor::T;
        board[3][4] = CellColor::T;
        board[3][5] = CellColor::T;
        board[4][5] = CellColor::T;

        let mut cells = find_falling_piece_cells(&board, Some(CellColor::T));
        cells.sort_unstable();

        assert_eq!(cells, vec![(2, 5), (3, 4), (3, 5), (4, 5)]);
    }

    #[test]
    fn build_field_excludes_only_visible_falling_cells() {
        let mut board = empty_board();
        board[0][4] = CellColor::I;
        board[1][4] = CellColor::I;
        board[19][0] = CellColor::Garbage;

        let field = build_field_from_vision(&board, Some(CellColor::I));

        assert!(!field[19][4]);
        assert!(!field[18][4]);
        assert!(field[0][0]);
    }

    #[test]
    fn signature_ignores_spawn_piece_motion_but_tracks_stack() {
        let mut state = GameState {
            board: empty_board(),
            current_piece: Some(CellColor::T),
            hold_piece: None,
            hold_available: true,
            next_queue: vec![CellColor::I, CellColor::O],
            is_active: true,
            incoming_garbage: 0,
            vision_confidence: 1.0,
        };
        state.board[2][5] = CellColor::T;
        state.board[3][4] = CellColor::T;
        state.board[3][5] = CellColor::T;
        state.board[3][6] = CellColor::T;

        let original = game_state_signature(&state);

        state.board[2][5] = CellColor::Empty;
        state.board[3][4] = CellColor::Empty;
        state.board[3][5] = CellColor::Empty;
        state.board[3][6] = CellColor::Empty;
        state.board[1][5] = CellColor::T;
        state.board[2][4] = CellColor::T;
        state.board[2][5] = CellColor::T;
        state.board[2][6] = CellColor::T;

        assert_eq!(game_state_signature(&state), original);

        state.board[19][0] = CellColor::Garbage;

        assert_ne!(game_state_signature(&state), original);
    }

    #[test]
    fn build_field_keeps_same_color_stack_piece_below_spawn() {
        let mut board = empty_board();
        board[15][3] = CellColor::O;
        board[15][4] = CellColor::O;
        board[16][3] = CellColor::O;
        board[16][4] = CellColor::O;

        let field = build_field_from_vision(&board, Some(CellColor::O));

        assert!(field[4][3]);
        assert!(field[4][4]);
        assert!(field[3][3]);
        assert!(field[3][4]);
    }

    #[test]
    fn fresh_bag_guard_accepts_unique_prefix() {
        assert!(sequence_matches_fresh_bag(&[
            Piece::I,
            Piece::O,
            Piece::T,
            Piece::S,
            Piece::Z,
        ]));
    }

    #[test]
    fn fresh_bag_guard_rejects_duplicate_before_refill() {
        assert!(!sequence_matches_fresh_bag(&[Piece::I, Piece::O, Piece::I]));
    }

    #[test]
    fn detects_preexisting_full_rows() {
        let mut field = [[false; 10]; 40];
        field[0] = [true; 10];
        field[19] = [true; 10];

        assert_eq!(preexisting_full_rows(&field), vec![0, 19]);
    }

    #[test]
    fn skips_suggestions_for_prefilled_full_rows() {
        let mut state = GameState {
            board: empty_board(),
            current_piece: Some(CellColor::I),
            hold_piece: None,
            hold_available: true,
            next_queue: vec![CellColor::O, CellColor::T],
            is_active: true,
            incoming_garbage: 0,
            vision_confidence: 1.0,
        };
        state.board[19] = [CellColor::Garbage; 10];

        let options = cold_clear::Options {
            threads: 1,
            ..Default::default()
        };
        let weights = cold_clear::evaluation::Standard::default();
        let cancel = AtomicBool::new(false);

        assert!(compute_suggestion(&state, &options, &weights, &cancel).is_none());
    }

    #[test]
    fn empty_hold_allows_next_piece_as_hold_option() {
        let state = GameState {
            board: empty_board(),
            current_piece: Some(CellColor::S),
            hold_piece: None,
            hold_available: true,
            next_queue: vec![CellColor::L, CellColor::I, CellColor::O],
            is_active: true,
            incoming_garbage: 0,
            vision_confidence: 1.0,
        };

        let options = cold_clear::Options {
            max_nodes: 1_000,
            threads: 1,
            mode: MovementMode::HardDropOnly,
            ..Default::default()
        };
        let weights = cold_clear::evaluation::Standard::default();
        let cancel = AtomicBool::new(false);

        let suggestion = compute_suggestion(&state, &options, &weights, &cancel)
            .expect("empty board should produce a direct S placement");

        assert!(matches!(
            suggestion.best_action,
            PlacementAction::Direct | PlacementAction::Hold
        ));
        assert!(matches!(
            suggestion.best.piece_color,
            CellColor::S | CellColor::L
        ));
        assert_eq!(suggestion.direct.piece_color, CellColor::S);
        assert_eq!(
            suggestion.hold_option.as_ref().map(|p| p.piece_color),
            Some(CellColor::L)
        );
    }

    #[test]
    fn unavailable_hold_keeps_best_on_current_piece() {
        let state = GameState {
            board: empty_board(),
            current_piece: Some(CellColor::S),
            hold_piece: Some(CellColor::L),
            hold_available: false,
            next_queue: vec![CellColor::I, CellColor::O],
            is_active: true,
            incoming_garbage: 0,
            vision_confidence: 1.0,
        };

        let options = cold_clear::Options {
            max_nodes: 1_000,
            threads: 1,
            mode: MovementMode::HardDropOnly,
            ..Default::default()
        };
        let weights = cold_clear::evaluation::Standard::default();
        let cancel = AtomicBool::new(false);

        let suggestion = compute_suggestion(&state, &options, &weights, &cancel)
            .expect("empty board should produce a direct S placement");

        assert_eq!(suggestion.best_action, PlacementAction::Direct);
        assert_eq!(suggestion.best.piece_color, CellColor::S);
        assert_eq!(suggestion.direct.piece_color, CellColor::S);
        assert!(suggestion.hold_option.is_none());
    }

    #[test]
    fn signature_tracks_hold_and_queue_context() {
        let mut state = GameState {
            board: empty_board(),
            current_piece: Some(CellColor::L),
            hold_piece: None,
            hold_available: true,
            next_queue: vec![CellColor::I, CellColor::O],
            is_active: true,
            incoming_garbage: 0,
            vision_confidence: 1.0,
        };

        let original = game_state_signature(&state);

        state.next_queue = vec![CellColor::O, CellColor::I];
        assert_ne!(game_state_signature(&state), original);

        state.next_queue = vec![CellColor::I, CellColor::O];
        state.hold_piece = Some(CellColor::T);
        assert_ne!(game_state_signature(&state), original);

        let with_hold_piece = game_state_signature(&state);
        state.hold_available = false;
        assert_ne!(game_state_signature(&state), with_hold_piece);
    }
}
