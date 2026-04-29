//! Local HTTP bridge used by the Chrome extension.
//!
//! The extension can read the TETR.IO canvas, but Cold Clear lives in this Rust
//! process. This tiny localhost API lets the extension send a captured board
//! state here and receive the same Cold Clear recommendation as the native bot.

use crate::ai::{self, PlacementAction};
use crate::config::AiConfig;
use crate::vision::{CellColor, GameState};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

const EXTENSION_API_ADDR: &str = "127.0.0.1:17777";
const MAX_BODY_BYTES: usize = 256 * 1024;

struct HttpRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

pub fn spawn(ai_cfg: AiConfig) {
    if let Err(error) = std::thread::Builder::new()
        .name("extension-api".into())
        .spawn(move || {
            if let Err(error) = run(ai_cfg) {
                tracing::error!("Extension Cold Clear API stopped: {error:#}");
            }
        })
    {
        tracing::error!("Failed to spawn extension Cold Clear API: {error}");
    }
}

fn run(ai_cfg: AiConfig) -> Result<()> {
    let listener = TcpListener::bind(EXTENSION_API_ADDR)
        .with_context(|| format!("failed to bind extension API at {EXTENSION_API_ADDR}"))?;
    let planner = Arc::new(ai::ColdClearPlanner::new(&ai_cfg));

    tracing::info!("Extension Cold Clear API listening at http://{EXTENSION_API_ADDR}");

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let planner = Arc::clone(&planner);
                std::thread::Builder::new()
                    .name("extension-api-request".into())
                    .spawn(move || {
                        if let Err(error) = handle_client(stream, planner) {
                            tracing::warn!("Extension API request failed: {error:#}");
                        }
                    })
                    .context("failed to spawn extension API request handler")?;
            }
            Err(error) => tracing::warn!("Extension API connection failed: {error}"),
        }
    }

    Ok(())
}

fn handle_client(mut stream: TcpStream, planner: Arc<ai::ColdClearPlanner>) -> Result<()> {
    let request = read_request(&mut stream)?;

    match (request.method.as_str(), request.path.as_str()) {
        ("OPTIONS", _) => write_empty(&mut stream, 204),
        ("GET", "/health") => write_json(&mut stream, 200, &json!({ "ok": true })),
        ("POST", "/suggest") => {
            let body: Value = serde_json::from_slice(&request.body).context("invalid JSON body")?;
            let game_state = parse_game_state(&body)?;
            match planner.suggest(&game_state) {
                Some(suggestion) => write_json(
                    &mut stream,
                    200,
                    &json!({
                        "success": true,
                        "recommendation": suggestion_to_json(&suggestion),
                    }),
                ),
                None => write_json(
                    &mut stream,
                    200,
                    &json!({
                        "success": false,
                        "error": "Cold Clear did not return a placement",
                    }),
                ),
            }
        }
        ("POST", "/prefetch") => {
            let body: Value = serde_json::from_slice(&request.body).context("invalid JSON body")?;
            let game_state = parse_game_state(&body)?;
            let prefetch = planner
                .prefetch(&game_state)
                .into_iter()
                .map(|(piece, placement)| {
                    json!({
                        "piece": cell_name(piece),
                        "placement": placement_to_json(&placement),
                    })
                })
                .collect::<Vec<_>>();

            write_json(
                &mut stream,
                200,
                &json!({
                    "success": true,
                    "prefetch": prefetch,
                }),
            )
        }
        _ => write_json(
            &mut stream,
            404,
            &json!({
                "success": false,
                "error": "Not found",
            }),
        ),
    }
}

fn read_request(stream: &mut TcpStream) -> Result<HttpRequest> {
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();

    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;

    loop {
        let read = stream.read(&mut chunk).context("failed to read request")?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..read]);

        if data.len() > MAX_BODY_BYTES {
            bail!("request body is too large");
        }

        if header_end.is_none() {
            if let Some(pos) = find_header_end(&data) {
                let headers = std::str::from_utf8(&data[..pos]).context("headers are not UTF-8")?;
                content_length = parse_content_length(headers)?;
                header_end = Some(pos + 4);
            }
        }

        if let Some(body_start) = header_end {
            if data.len() >= body_start + content_length {
                break;
            }
        }
    }

    let body_start = header_end.ok_or_else(|| anyhow!("request headers were incomplete"))?;
    let headers = std::str::from_utf8(&data[..body_start - 4]).context("headers are not UTF-8")?;
    let request_line = headers
        .lines()
        .next()
        .ok_or_else(|| anyhow!("missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let body_end = body_start + content_length;
    let body = data
        .get(body_start..body_end)
        .ok_or_else(|| anyhow!("request body was incomplete"))?
        .to_vec();

    Ok(HttpRequest { method, path, body })
}

fn find_header_end(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_content_length(headers: &str) -> Result<usize> {
    for line in headers.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                return value
                    .trim()
                    .parse::<usize>()
                    .context("invalid content-length");
            }
        }
    }
    Ok(0)
}

fn write_empty(stream: &mut TcpStream, status: u16) -> Result<()> {
    write_response(stream, status, "text/plain; charset=utf-8", b"")
}

fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> Result<()> {
    let body = serde_json::to_vec(value).context("failed to encode JSON response")?;
    write_response(stream, status, "application/json; charset=utf-8", &body)
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        _ => "OK",
    };
    let headers = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Length: {}\r\n\
         Content-Type: {content_type}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    stream
        .write_all(headers.as_bytes())
        .context("failed to write response headers")?;
    stream
        .write_all(body)
        .context("failed to write response body")?;
    Ok(())
}

fn parse_game_state(value: &Value) -> Result<GameState> {
    let state = value.get("state").unwrap_or(value);
    let board_json = state
        .get("board")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("missing board"))?;
    if board_json.len() != 20 {
        bail!("board must have 20 rows");
    }

    let mut board = [[CellColor::Empty; 10]; 20];
    for (row_idx, row_value) in board_json.iter().enumerate() {
        let row = row_value
            .as_array()
            .ok_or_else(|| anyhow!("board row {row_idx} is not an array"))?;
        if row.len() != 10 {
            bail!("board row {row_idx} must have 10 columns");
        }
        for (col_idx, cell_value) in row.iter().enumerate() {
            board[row_idx][col_idx] = parse_cell(cell_value)?;
        }
    }

    Ok(GameState {
        board,
        current_piece: parse_optional_piece(state.get("currentPiece"))?,
        hold_piece: parse_optional_piece(state.get("holdPiece"))?,
        hold_available: parse_hold_available(state),
        next_queue: parse_next_queue(state.get("nextQueue"))?,
        is_active: state
            .get("isActive")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        incoming_garbage: state
            .get("incomingGarbage")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32,
        vision_confidence: 1.0,
    })
}

fn parse_hold_available(state: &Value) -> bool {
    if let Some(value) = state.get("holdAvailable").and_then(Value::as_bool) {
        return value;
    }
    if state
        .get("holdLocked")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || state
            .get("holdGrayed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return false;
    }
    true
}

fn parse_next_queue(value: Option<&Value>) -> Result<Vec<CellColor>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(queue) = value.as_array() else {
        bail!("nextQueue must be an array");
    };
    queue
        .iter()
        .filter_map(|piece| match parse_optional_piece(Some(piece)) {
            Ok(Some(piece)) => Some(Ok(piece)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

fn parse_optional_piece(value: Option<&Value>) -> Result<Option<CellColor>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let piece = parse_cell(value)?;
    match piece {
        CellColor::Empty | CellColor::Garbage => Ok(None),
        piece => Ok(Some(piece)),
    }
}

fn parse_cell(value: &Value) -> Result<CellColor> {
    let text = value
        .as_str()
        .ok_or_else(|| anyhow!("cell value must be a string"))?;
    match text.trim().to_ascii_uppercase().as_str() {
        "" | "-" | "_" | "EMPTY" => Ok(CellColor::Empty),
        "I" => Ok(CellColor::I),
        "O" => Ok(CellColor::O),
        "T" => Ok(CellColor::T),
        "S" => Ok(CellColor::S),
        "Z" => Ok(CellColor::Z),
        "J" => Ok(CellColor::J),
        "L" => Ok(CellColor::L),
        "G" | "GARBAGE" => Ok(CellColor::Garbage),
        other => bail!("unknown cell value {other:?}"),
    }
}

fn suggestion_to_json(suggestion: &ai::AiSuggestion) -> Value {
    let best = placement_to_json(&suggestion.best);
    json!({
        "source": "cold-clear",
        "action": action_name(suggestion.best_action),
        "piece": cell_name(suggestion.best.piece_color),
        "cells": cells_row_col(&suggestion.best.cells),
        "column": placement_column(&suggestion.best),
        "row": placement_row(&suggestion.best),
        "direct": placement_to_json(&suggestion.direct),
        "hold": suggestion.hold_option.as_ref().map(placement_to_json),
        "best": best,
    })
}

fn placement_to_json(placement: &ai::OverlayPlacement) -> Value {
    json!({
        "piece": cell_name(placement.piece_color),
        "cells": cells_row_col(&placement.cells),
        "column": placement_column(placement),
        "row": placement_row(placement),
    })
}

fn cells_row_col(cells: &[(i32, i32); 4]) -> Vec<[i32; 2]> {
    cells.iter().map(|&(col, row)| [row, col]).collect()
}

fn placement_column(placement: &ai::OverlayPlacement) -> i32 {
    placement
        .cells
        .iter()
        .map(|&(col, _)| col)
        .min()
        .unwrap_or(-1)
}

fn placement_row(placement: &ai::OverlayPlacement) -> i32 {
    placement
        .cells
        .iter()
        .map(|&(_, row)| row)
        .max()
        .unwrap_or(-1)
}

fn action_name(action: PlacementAction) -> &'static str {
    match action {
        PlacementAction::Direct => "Direct",
        PlacementAction::Hold => "Hold",
    }
}

fn cell_name(cell: CellColor) -> &'static str {
    match cell {
        CellColor::I => "I",
        CellColor::O => "O",
        CellColor::T => "T",
        CellColor::S => "S",
        CellColor::Z => "Z",
        CellColor::J => "J",
        CellColor::L => "L",
        CellColor::Empty => "empty",
        CellColor::Garbage => "garbage",
    }
}
