// content.js - TETR.IO Game State Extractor
// This script runs on tetr.io and extracts game state for the bot

(function() {
    'use strict';

    // Game state object that will be sent to the bot
    let gameState = {
        board: null,
        currentPiece: null,
        holdPiece: null,
        holdAvailable: true,
        nextQueue: [],
        isActive: false,
        incomingGarbage: 0,
        score: 0,
        level: 0,
        lines: 0
    };

    const COLD_CLEAR_API_URL = 'http://127.0.0.1:17777/suggest';
    const COLD_CLEAR_PREFETCH_URL = 'http://127.0.0.1:17777/prefetch';
    const COLD_CLEAR_TIMEOUT_MS = 5000;
    let lastColdClearSignature = null;
    let lastColdClearRecommendation = null;
    let coldClearInFlightSignature = null;
    let coldClearInFlight = null;
    let prefetchInFlightSignature = null;
    let prefetchInFlight = null;
    const prefetchCache = new Map();
    let latestExtractionId = 0;

    // Piece color mapping (TETR.IO piece colors)
    const PIECE_COLORS = {
        I: '#00f0f0',
        O: '#f0f000',
        T: '#a000f0',
        S: '#00f000',
        Z: '#f00000',
        J: '#0000f0',
        L: '#f0a000'
    };

    // Reverse mapping from color to piece
    const COLOR_TO_PIECE = {};
    Object.entries(PIECE_COLORS).forEach(([piece, color]) => {
        COLOR_TO_PIECE[color.toLowerCase()] = piece;
    });

    // Find the game canvas
    function findGameCanvas() {
        const canvases = document.querySelectorAll('canvas');
        for (const canvas of canvases) {
            if (canvas.width > 200 && canvas.height > 400 && isCanvasVisible(canvas)) {
                return canvas;
            }
        }
        return null;
    }

    function isCanvasVisible(canvas) {
        if (!canvas || !canvas.isConnected) return false;
        const rect = canvas.getBoundingClientRect();
        return rect.width > 50
            && rect.height > 100
            && rect.bottom > 0
            && rect.right > 0
            && rect.top < window.innerHeight
            && rect.left < window.innerWidth;
    }

    function getCanvasMetrics(canvas) {
        const rect = canvas.getBoundingClientRect();
        return {
            canvasWidth: canvas.width,
            canvasHeight: canvas.height,
            rectLeft: rect.left,
            rectTop: rect.top,
            rectWidth: rect.width,
            rectHeight: rect.height,
            viewportWidth: window.innerWidth,
            viewportHeight: window.innerHeight,
            devicePixelRatio: window.devicePixelRatio || 1
        };
    }

    function estimateBoardGeometry(width, height) {
        // On the MacBook Air/Chrome TETR.IO layout, the 20-row board occupies
        // about 69.5% of the game canvas height. The previous 80% estimate
        // sampled below the real grid and confused locked pieces with current.
        const cellSize = Math.max(4, Math.round((height * 0.695) / 20));
        const boardPixelWidth = cellSize * 10;
        const boardPixelHeight = cellSize * 20;
        const boardStartX = Math.floor((width - boardPixelWidth) / 2);
        const boardStartY = Math.floor((height - boardPixelHeight) / 2);

        return {
            boardWidth: 10,
            boardHeight: 20,
            cellSize,
            boardStartX,
            boardStartY,
            holdCenterX: boardStartX - Math.floor(cellSize * 2.8),
            holdCenterY: boardStartY + Math.floor(cellSize * 2.0),
            nextCenterX: boardStartX + boardPixelWidth + Math.floor(cellSize * 2.8),
            nextStartY: boardStartY + Math.floor(cellSize * 1.4)
        };
    }

    function readRawPixel(ctx, x, y, width, height) {
        const sx = Math.min(width - 1, Math.max(0, Math.floor(x)));
        const sy = Math.min(height - 1, Math.max(0, Math.floor(y)));
        return ctx.getImageData(sx, sy, 1, 1).data;
    }

    function readPixel(ctx, x, y, width, height, options = {}) {
        const pixel = readRawPixel(ctx, x, y, width, height);
        return classifyColor(pixel[0], pixel[1], pixel[2], options);
    }

    function countPieceVote(votes, piece) {
        if (piece !== 'empty' && piece !== 'garbage') {
            votes.set(piece, (votes.get(piece) || 0) + 1);
        }
    }

    function isOccupiedCell(cell) {
        return cell && cell !== 'empty';
    }

    function sampleCell(ctx, x, y, cellSize, width, height) {
        const offset = Math.max(2, Math.floor(cellSize * 0.22));
        const points = [
            [x, y],
            [x - offset, y],
            [x + offset, y],
            [x, y - offset],
            [x, y + offset]
        ];
        const votes = new Map();

        for (const [px, py] of points) {
            const piece = readPixel(ctx, px, py, width, height);
            votes.set(piece, (votes.get(piece) || 0) + 1);
        }

        const sorted = [...votes.entries()].sort((a, b) => b[1] - a[1]);
        const [piece, count] = sorted[0] || ['empty', 0];
        if (piece === 'empty') return 'empty';

        // Board cells need a real majority. A 1-2 point color hit is usually a
        // grid line, text, animated background, or anti-aliased edge.
        return count >= 3 ? piece : 'empty';
    }

    function sampleBoardFromContext(ctx, width, height) {
        const { boardWidth, boardHeight, cellSize, boardStartX, boardStartY } = estimateBoardGeometry(width, height);
        const board = [];

        for (let row = 0; row < boardHeight; row++) {
            const boardRow = [];
            for (let col = 0; col < boardWidth; col++) {
                const x = Math.floor(boardStartX + col * cellSize + cellSize / 2);
                const y = Math.floor(boardStartY + row * cellSize + cellSize / 2);
                boardRow.push(sampleCell(ctx, x, y, cellSize, width, height));
            }
            board.push(boardRow);
        }

        return board;
    }

    function samplePieceRegionInfo(ctx, centerX, centerY, cellSize, width, height, options = {}) {
        const votes = new Map();
        const dimVotes = new Map();
        let mutedVotes = 0;
        let sampleCount = 0;
        const halfWidth = Math.floor(cellSize * 2.1);
        const halfHeight = Math.floor(cellSize * 1.7);
        const step = Math.max(2, Math.floor(cellSize / 10));

        for (let y = centerY - halfHeight; y <= centerY + halfHeight; y += step) {
            for (let x = centerX - halfWidth; x <= centerX + halfWidth; x += step) {
                const pixel = readRawPixel(ctx, x, y, width, height);
                sampleCount++;
                countPieceVote(votes, classifyPreviewColor(pixel[0], pixel[1], pixel[2]));
                countPieceVote(dimVotes, classifyDimPreviewColor(pixel[0], pixel[1], pixel[2]));
                if (isMutedPreviewPixel(pixel[0], pixel[1], pixel[2])) {
                    mutedVotes++;
                }
            }
        }

        const best = [...votes.entries()].sort((a, b) => b[1] - a[1])[0];
        const dimBest = [...dimVotes.entries()].sort((a, b) => b[1] - a[1])[0];
        sampleCount = Math.max(1, sampleCount);
        const minimumVotes = Math.max(18, Math.floor(sampleCount * 0.08));
        const dimMinimumVotes = Math.max(18, Math.floor(sampleCount * 0.06));
        const mutedMinimumVotes = Math.max(18, Math.floor(sampleCount * 0.08));
        const strongPiece = best && best[1] >= minimumVotes ? best[0] : null;
        const dimPiece = dimBest && dimBest[1] >= dimMinimumVotes ? dimBest[0] : null;
        const piece = strongPiece || (options.allowDimPiece ? dimPiece : null);
        const grayed = !strongPiece && (Boolean(dimPiece) || mutedVotes >= mutedMinimumVotes);

        return {
            piece,
            occupied: Boolean(piece) || mutedVotes >= mutedMinimumVotes,
            available: !grayed,
            grayed
        };
    }

    function samplePieceRegion(ctx, centerX, centerY, cellSize, width, height) {
        return samplePieceRegionInfo(ctx, centerX, centerY, cellSize, width, height).piece;
    }

    function sampleHoldRegion(ctx, centerX, centerY, cellSize, width, height) {
        return samplePieceRegionInfo(ctx, centerX, centerY, cellSize, width, height, {
            allowDimPiece: true
        });
    }

    function samplePieceBox(ctx, x0, y0, boxWidth, boxHeight, cellSize, width, height) {
        const votes = new Map();
        const step = Math.max(2, Math.floor(cellSize / 10));

        for (let y = y0; y <= y0 + boxHeight; y += step) {
            for (let x = x0; x <= x0 + boxWidth; x += step) {
                const pixel = readRawPixel(ctx, x, y, width, height);
                countPieceVote(votes, classifyPreviewColor(pixel[0], pixel[1], pixel[2]));
            }
        }

        const best = [...votes.entries()].sort((a, b) => b[1] - a[1])[0];
        const sampleCount = Math.max(1, Math.floor((boxWidth / step) * (boxHeight / step)));
        const minimumVotes = Math.max(16, Math.floor(sampleCount * 0.06));
        return best && best[1] >= minimumVotes ? best[0] : null;
    }

    function detectCurrentPieceFromSpawn(ctx, width, height) {
        const geometry = estimateBoardGeometry(width, height);
        const searchX = geometry.boardStartX + geometry.cellSize * 2.2;
        const searchY = geometry.boardStartY - geometry.cellSize * 3.6;
        const searchWidth = geometry.cellSize * 5.6;
        const searchHeight = geometry.cellSize * 4.2;

        return samplePieceBox(
            ctx,
            searchX,
            searchY,
            searchWidth,
            searchHeight,
            geometry.cellSize,
            width,
            height
        );
    }

    function detectCurrentPieceFromBoard(board) {
        if (!board) return null;
        const visited = Array.from({ length: board.length }, () => Array(10).fill(false));
        const components = [];

        for (let row = 0; row < board.length; row++) {
            for (let col = 0; col < board[row].length; col++) {
                if (visited[row][col]) continue;
                const piece = board[row][col];
                if (piece === 'empty' || piece === 'garbage') continue;

                const stack = [[row, col]];
                const cells = [];
                visited[row][col] = true;

                while (stack.length) {
                    const [r, c] = stack.pop();
                    cells.push([r, c]);

                    for (const [nr, nc] of [[r - 1, c], [r + 1, c], [r, c - 1], [r, c + 1]]) {
                        if (nr < 0 || nr >= board.length || nc < 0 || nc >= board[nr].length) continue;
                        if (visited[nr][nc] || board[nr][nc] !== piece) continue;
                        visited[nr][nc] = true;
                        stack.push([nr, nc]);
                    }
                }

                const rows = cells.map(([r]) => r);
                components.push({
                    piece,
                    size: cells.length,
                    minRow: Math.min(...rows),
                    maxRow: Math.max(...rows)
                });
            }
        }

        if (!components.length) return null;

        const activeCandidates = components.filter((component) => {
            return component.size <= 4 && component.minRow <= 3;
        });
        if (!activeCandidates.length) return null;

        activeCandidates.sort((a, b) => {
            const aLooksActive = a.size <= 4 ? 0 : 1;
            const bLooksActive = b.size <= 4 ? 0 : 1;
            return a.minRow - b.minRow || aLooksActive - bLooksActive || a.size - b.size;
        });

        return activeCandidates[0].piece;
    }

    function findFallingPieceCells(board, currentPiece) {
        if (!board || !currentPiece || currentPiece === 'empty' || currentPiece === 'garbage') {
            return [];
        }

        const visited = Array.from({ length: board.length }, () => Array(10).fill(false));
        const candidates = [];

        for (let row = 0; row < board.length; row++) {
            for (let col = 0; col < board[row].length; col++) {
                if (visited[row][col] || board[row][col] !== currentPiece) continue;

                const stack = [[row, col]];
                const cells = [];
                visited[row][col] = true;

                while (stack.length) {
                    const [r, c] = stack.pop();
                    cells.push([r, c]);

                    for (const [nr, nc] of [[r - 1, c], [r + 1, c], [r, c - 1], [r, c + 1]]) {
                        if (nr < 0 || nr >= board.length || nc < 0 || nc >= board[nr].length) continue;
                        if (visited[nr][nc] || board[nr][nc] !== currentPiece) continue;
                        visited[nr][nc] = true;
                        stack.push([nr, nc]);
                    }
                }

                const rows = cells.map(([r]) => r);
                const minRow = Math.min(...rows);
                if (cells.length <= 4 && minRow <= 3) {
                    candidates.push({
                        cells,
                        minRow,
                        missingCells: 4 - cells.length,
                        maxRow: Math.max(...rows),
                        minCol: Math.min(...cells.map(([, c]) => c))
                    });
                }
            }
        }

        candidates.sort((a, b) => {
            return a.minRow - b.minRow
                || a.missingCells - b.missingCells
                || a.maxRow - b.maxRow
                || a.minCol - b.minCol;
        });

        return candidates[0]?.cells || [];
    }

    function boardWithoutFallingPiece(board, currentPiece) {
        if (!board) return board;
        const stripped = board.map((row) => row.slice());
        for (const [row, col] of findFallingPieceCells(board, currentPiece)) {
            stripped[row][col] = 'empty';
        }
        return stripped;
    }

    function extractSidePieces(ctx, width, height) {
        const geometry = estimateBoardGeometry(width, height);
        const holdPreview = sampleHoldRegion(
            ctx,
            geometry.holdCenterX,
            geometry.holdCenterY,
            geometry.cellSize,
            width,
            height
        );
        const nextQueue = [];

        for (let i = 0; i < 5; i++) {
            const piece = samplePieceRegion(
                ctx,
                geometry.nextCenterX,
                geometry.nextStartY + i * geometry.cellSize * 2.6,
                geometry.cellSize,
                width,
                height
            );
            if (piece) nextQueue.push(piece);
        }

        return {
            holdPiece: holdPreview.piece,
            holdAvailable: holdPreview.available,
            nextQueue
        };
    }

    function extractStateFromContext(ctx, width, height) {
        const board = sampleBoardFromContext(ctx, width, height);
        const sidePieces = extractSidePieces(ctx, width, height);
        const spawnPiece = detectCurrentPieceFromSpawn(ctx, width, height);
        const inferredPiece = inferSpawnedPiece(gameState.nextQueue, sidePieces.nextQueue);
        const boardPiece = detectCurrentPieceFromBoard(board);
        const currentPiece = spawnPiece || inferredPiece || boardPiece;
        const boardVisible = isPlayableBoardState(board, currentPiece, sidePieces.nextQueue);
        return {
            board,
            boardVisible,
            currentPiece: boardVisible ? currentPiece : null,
            currentPieceSource: spawnPiece ? 'spawn' : (inferredPiece ? 'queue' : (boardPiece ? 'board' : 'none')),
            holdPiece: sidePieces.holdPiece,
            holdAvailable: sidePieces.holdAvailable,
            nextQueue: sidePieces.nextQueue
        };
    }

    function inferSpawnedPiece(previousQueue, currentQueue) {
        if (!previousQueue || previousQueue.length < 2 || !currentQueue || !currentQueue.length) {
            return null;
        }
        const comparable = Math.min(previousQueue.length - 1, currentQueue.length);
        for (let i = 0; i < comparable; i++) {
            if (previousQueue[i + 1] !== currentQueue[i]) return null;
        }
        return previousQueue[0] || null;
    }

    function isPlayableBoardState(board, currentPiece, nextQueue) {
        if (!board || board.length !== 20 || !board.every((row) => row.length === 10)) {
            return false;
        }
        if (board.some((row) => row.every(isOccupiedCell))) {
            return false;
        }
        const occupied = board.flat().filter(isOccupiedCell).length;
        return Boolean(currentPiece) || (nextQueue && nextQueue.length >= 2) || occupied >= 4;
    }

    // Extract board state from a 2D canvas when the page exposes one.
    function extractStateFromCanvas(canvas) {
        const ctx = canvas.getContext('2d', { willReadFrequently: true });
        if (!ctx) return null;

        try {
            return extractStateFromContext(ctx, canvas.width, canvas.height);
        } catch (error) {
            console.warn('[TETR.IO Bot Helper] Direct canvas read failed:', error);
            return null;
        }
    }

    // Convert RGB to hex
    function rgbToHex(r, g, b) {
        return '#' + [r, g, b].map(x => x.toString(16).padStart(2, '0')).join('');
    }

    // Classify a color to a piece
    function classifyColor(r, g, b, options = {}) {
        // Check for empty (dark background)
        if (r < 30 && g < 30 && b < 30) {
            return 'empty';
        }

        // Calculate brightness and saturation
        const brightness = (r + g + b) / 3;
        const max = Math.max(r, g, b);
        const min = Math.min(r, g, b);
        const saturation = max === 0 ? 0 : (max - min) / max;

        // Filter out ghost pieces on the board. Side previews may be dimmed after hold.
        if (!options.allowDim && brightness < 80) {
            return 'empty';
        }
        if (options.allowDim && max < 45) {
            return 'empty';
        }

        // Classify based on hue
        if (saturation < 0.2) {
            return brightness > 150 ? 'garbage' : 'empty';
        }

        const hue = rgbToHue(r, g, b);

        // Classify based on hue ranges
        if (hue >= 345 || hue <= 15) return 'Z';      // Red
        if (hue >= 16 && hue <= 45) return 'L';       // Orange
        if (hue >= 46 && hue <= 75) return 'O';       // Yellow
        if (hue >= 76 && hue <= 150) return 'S';      // Green
        if (hue >= 151 && hue <= 195) return 'I';     // Cyan
        if (hue >= 196 && hue <= 265) return 'J';     // Blue
        if (hue >= 266 && hue <= 344) return 'T';     // Purple

        return 'empty';
    }

    function classifyPreviewColor(r, g, b) {
        const brightness = (r + g + b) / 3;
        const max = Math.max(r, g, b);
        const min = Math.min(r, g, b);
        const saturation = max === 0 ? 0 : (max - min) / max;

        // Side boxes are transparent over the animated background. Require a
        // strong, block-like chroma signal so mountains/space don't become J/T.
        if (brightness < 70 || max < 95 || saturation < 0.42) {
            return 'empty';
        }

        return classifyColor(r, g, b, { allowDim: true });
    }

    function classifyDimPreviewColor(r, g, b) {
        const brightness = (r + g + b) / 3;
        const max = Math.max(r, g, b);
        const min = Math.min(r, g, b);
        const saturation = max === 0 ? 0 : (max - min) / max;

        if (brightness < 45 || max < 55 || saturation < 0.18) {
            return 'empty';
        }

        return classifyColor(r, g, b, { allowDim: true });
    }

    function isMutedPreviewPixel(r, g, b) {
        const brightness = (r + g + b) / 3;
        const max = Math.max(r, g, b);
        const min = Math.min(r, g, b);
        const saturation = max === 0 ? 0 : (max - min) / max;

        return brightness >= 55
            && brightness <= 210
            && max >= 60
            && saturation < 0.18;
    }

    // Convert RGB to hue
    function rgbToHue(r, g, b) {
        r /= 255; g /= 255; b /= 255;
        const max = Math.max(r, g, b);
        const min = Math.min(r, g, b);
        const delta = max - min;

        if (delta === 0) return 0;

        let hue = 0;
        if (max === r) {
            hue = 60 * (((g - b) / delta) % 6);
        } else if (max === g) {
            hue = 60 * (((b - r) / delta) + 2);
        } else {
            hue = 60 * (((r - g) / delta) + 4);
        }

        if (hue < 0) hue += 360;
        return hue;
    }

    // Find current piece from DOM
    function findCurrentPiece() {
        // TETR.IO stores piece info in various ways
        // Try to find from game state objects
        const pieces = document.querySelectorAll('[class*="piece"]');
        for (const piece of pieces) {
            const style = piece.getAttribute('style') || '';
            // Try to extract color from style
            const colorMatch = style.match(/#([0-9a-fA-F]{6})/);
            if (colorMatch) {
                const color = '#' + colorMatch[1].toLowerCase();
                if (COLOR_TO_PIECE[color]) {
                    return COLOR_TO_PIECE[color];
                }
            }
        }
        return null;
    }

    function requestVisibleTabImage() {
        return new Promise((resolve) => {
            chrome.runtime.sendMessage({ action: 'captureVisibleTab' }, (response) => {
                if (chrome.runtime.lastError) {
                    resolve({ success: false, error: chrome.runtime.lastError.message });
                    return;
                }
                resolve(response || { success: false, error: 'No screenshot response' });
            });
        });
    }

    function loadImage(dataUrl) {
        return new Promise((resolve, reject) => {
            const image = new Image();
            image.onload = () => resolve(image);
            image.onerror = () => reject(new Error('Failed to load screenshot image'));
            image.src = dataUrl;
        });
    }

    async function extractStateFromScreenshot(canvas) {
        const screenshot = await requestVisibleTabImage();
        if (!screenshot.success || !screenshot.image) {
            throw new Error(screenshot.error || 'Screenshot capture failed');
        }

        const image = await loadImage(screenshot.image);
        const metrics = getCanvasMetrics(canvas);
        const scaleX = image.width / metrics.viewportWidth;
        const scaleY = image.height / metrics.viewportHeight;

        const cropX = Math.max(0, Math.round(metrics.rectLeft * scaleX));
        const cropY = Math.max(0, Math.round(metrics.rectTop * scaleY));
        const cropWidth = Math.max(1, Math.round(metrics.rectWidth * scaleX));
        const cropHeight = Math.max(1, Math.round(metrics.rectHeight * scaleY));

        const scratch = document.createElement('canvas');
        scratch.width = metrics.canvasWidth;
        scratch.height = metrics.canvasHeight;
        const ctx = scratch.getContext('2d', { willReadFrequently: true });
        if (!ctx) return null;

        ctx.drawImage(
            image,
            cropX,
            cropY,
            cropWidth,
            cropHeight,
            0,
            0,
            scratch.width,
            scratch.height
        );

        return extractStateFromContext(ctx, scratch.width, scratch.height);
    }

    function coldClearSignature(state) {
        return JSON.stringify({
            board: boardWithoutFallingPiece(state.board, state.currentPiece),
            currentPiece: state.currentPiece,
            holdPiece: state.holdPiece,
            holdAvailable: state.holdAvailable !== false,
            nextQueue: state.nextQueue,
            incomingGarbage: state.incomingGarbage || 0
        });
    }

    function coldClearStatePayload(state) {
        return {
            board: state.board,
            currentPiece: state.currentPiece,
            holdPiece: state.holdPiece,
            holdAvailable: state.holdAvailable !== false,
            nextQueue: state.nextQueue,
            incomingGarbage: state.incomingGarbage || 0,
            isActive: state.isActive
        };
    }

    function cachedDirectRecommendation(placement) {
        return {
            source: 'cold-clear-prefetch',
            action: 'Direct',
            piece: placement.piece,
            cells: placement.cells,
            column: placement.column,
            row: placement.row,
            direct: placement,
            hold: null,
            best: placement
        };
    }

    function storePrefetchPlacements(prefetch) {
        if (!Array.isArray(prefetch)) return;
        for (const item of prefetch) {
            if (item?.piece && item?.placement?.cells) {
                prefetchCache.set(item.piece, item.placement);
            }
        }
    }

    function requestColdClearPrefetch(state, signature) {
        if (!state?.board || !state.currentPiece || !state.nextQueue?.length) {
            return null;
        }
        if (signature === prefetchInFlightSignature && prefetchInFlight) {
            return prefetchInFlight;
        }

        const requestPromise = (async () => {
            const controller = new AbortController();
            const timeout = setTimeout(() => controller.abort(), COLD_CLEAR_TIMEOUT_MS);

            try {
                const response = await fetch(COLD_CLEAR_PREFETCH_URL, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ state: coldClearStatePayload(state) }),
                    signal: controller.signal
                });
                const payload = await response.json();
                if (response.ok && payload.success) {
                    storePrefetchPlacements(payload.prefetch);
                }
            } catch (error) {
                console.debug('[TETR.IO Bot Helper] Prefetch unavailable:', error);
            } finally {
                clearTimeout(timeout);
            }
        })();

        prefetchInFlightSignature = signature;
        prefetchInFlight = requestPromise;

        requestPromise.finally(() => {
            if (prefetchInFlightSignature === signature) {
                prefetchInFlightSignature = null;
                prefetchInFlight = null;
            }
        });

        return requestPromise;
    }

    async function requestColdClearRecommendation(state) {
        if (!state?.board || !state.currentPiece) {
            lastColdClearSignature = null;
            lastColdClearRecommendation = null;
            return { recommendation: null, error: null };
        }

        const signature = coldClearSignature(state);
        if (signature === lastColdClearSignature) {
            return { recommendation: lastColdClearRecommendation, error: null };
        }
        if (signature === coldClearInFlightSignature && coldClearInFlight) {
            return coldClearInFlight;
        }

        const requestPromise = (async () => {
            const controller = new AbortController();
            const timeout = setTimeout(() => controller.abort(), COLD_CLEAR_TIMEOUT_MS);

            try {
                const response = await fetch(COLD_CLEAR_API_URL, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                        state: coldClearStatePayload(state)
                    }),
                    signal: controller.signal
                });
                const payload = await response.json();
                if (!response.ok || !payload.success || !payload.recommendation) {
                    throw new Error(payload.error || `Cold Clear API returned HTTP ${response.status}`);
                }
                lastColdClearSignature = signature;
                lastColdClearRecommendation = payload.recommendation;
                requestColdClearPrefetch(state, signature);
                return { recommendation: payload.recommendation, error: null };
            } catch (error) {
                lastColdClearSignature = null;
                lastColdClearRecommendation = null;
                return {
                    recommendation: null,
                    error: error.name === 'AbortError'
                        ? 'Cold Clear timed out'
                        : 'Cold Clear bridge unavailable; start the Rust bot'
                };
            } finally {
                clearTimeout(timeout);
            }
        })();

        coldClearInFlightSignature = signature;
        coldClearInFlight = requestPromise;

        try {
            return await requestPromise;
        } finally {
            if (coldClearInFlightSignature === signature) {
                coldClearInFlightSignature = null;
                coldClearInFlight = null;
            }
        }
    }

    // Extract game state
    async function extractGameState() {
        if (!document.hasFocus() && gameState.board) {
            const cachedCanvas = findGameCanvas();
            if (!isCanvasVisible(cachedCanvas)) {
                hideRecommendationOverlay();
                return {
                    ...gameState,
                    isActive: false,
                    recommendation: null,
                    capturedAt: Date.now(),
                    focused: false,
                    source: 'hidden',
                    warning: 'TETR.IO board is not visible'
                };
            }
            drawRecommendationOverlay(cachedCanvas, gameState.recommendation, gameState);
            return {
                ...gameState,
                capturedAt: Date.now(),
                focused: false,
                source: 'cached-unfocused',
                warning: 'TETR.IO is out of focus; using last focused game state'
            };
        }

        const canvas = findGameCanvas();
        if (!canvas) {
            hideRecommendationOverlay();
            throw new Error('TETR.IO canvas not found. Refresh the TETR.IO tab after reloading the extension.');
        }
        const extractionId = ++latestExtractionId;

        let extracted = extractStateFromCanvas(canvas);
        let source = 'canvas';
        if (!extracted || !extracted.board) {
            extracted = await extractStateFromScreenshot(canvas);
            source = 'screenshot';
        }

        const capturedState = {
            ...gameState,
            board: extracted?.board || null,
            currentPiece: extracted?.currentPiece || findCurrentPiece(),
            currentPieceSource: extracted?.currentPieceSource || 'none',
            holdPiece: extracted?.holdPiece || null,
            holdAvailable: extracted?.holdAvailable !== false,
            nextQueue: extracted?.nextQueue || [],
            isActive: Boolean(extracted?.boardVisible),
            incomingGarbage: 0
        };

        if (!capturedState.isActive) {
            gameState.recommendation = null;
            prefetchCache.clear();
            hideRecommendationOverlay();
            throw new Error('Playable TETR.IO board is not visible');
        }

        if (!capturedState.board) {
            hideRecommendationOverlay();
            throw new Error('Board could not be read from canvas or screenshot');
        }

        const decisionSignature = coldClearSignature(capturedState);
        const isNewDecision = decisionSignature !== lastColdClearSignature
            && decisionSignature !== coldClearInFlightSignature;
        if (isNewDecision && capturedState.currentPiece && prefetchCache.has(capturedState.currentPiece)) {
            const cachedPlacement = prefetchCache.get(capturedState.currentPiece);
            prefetchCache.delete(capturedState.currentPiece);
            capturedState.recommendation = cachedDirectRecommendation(cachedPlacement);
            Object.assign(gameState, capturedState);
            drawRecommendationOverlay(canvas, gameState.recommendation, gameState);
        }

        const coldClear = await requestColdClearRecommendation(capturedState);
        if (extractionId !== latestExtractionId) {
            return {
                ...gameState,
                capturedAt: Date.now(),
                stale: true,
                warning: 'Skipped stale Cold Clear response'
            };
        }

        capturedState.recommendation = coldClear.recommendation;
        capturedState.coldClear = {
            connected: Boolean(coldClear.recommendation),
            error: coldClear.error
        };
        Object.assign(gameState, capturedState);

        drawRecommendationOverlay(canvas, gameState.recommendation, gameState);

        return {
            ...gameState,
            capturedAt: Date.now(),
            canvas: getCanvasMetrics(canvas),
            focused: document.hasFocus(),
            geometry: estimateBoardGeometry(canvas.width, canvas.height),
            source: gameState.board ? source : 'none',
            warning: coldClear.error || undefined
        };
    }

    function ensureRecommendationOverlay() {
        let overlay = document.getElementById('tetr-bot-recommendation-overlay');
        if (!overlay) {
            overlay = document.createElement('div');
            overlay.id = 'tetr-bot-recommendation-overlay';
            overlay.style.position = 'fixed';
            overlay.style.pointerEvents = 'none';
            overlay.style.zIndex = '2147483647';
            document.documentElement.appendChild(overlay);
        }
        return overlay;
    }

    function hideRecommendationOverlay() {
        const overlay = document.getElementById('tetr-bot-recommendation-overlay');
        if (!overlay) return;
        overlay.replaceChildren();
        overlay.style.display = 'none';
    }

    function drawRecommendationOverlay(canvas, recommendation, state = gameState) {
        const overlay = ensureRecommendationOverlay();
        overlay.replaceChildren();

        const placements = [];
        if (recommendation?.hold?.cells) {
            placements.push({
                ...recommendation.hold,
                opacity: '0.32'
            });
        }
        if (recommendation?.direct?.cells) {
            placements.push({
                ...recommendation.direct,
                opacity: '0.5'
            });
        } else if (recommendation?.best?.cells) {
            placements.push({
                ...recommendation.best,
                opacity: recommendation.action === 'Hold' ? '0.42' : '0.5'
            });
        } else if (recommendation?.cells) {
            placements.push({
                piece: recommendation.piece,
                cells: recommendation.cells,
                opacity: recommendation.action === 'Hold' ? '0.42' : '0.5'
            });
        }

        if (!isCanvasVisible(canvas) || !state?.isActive || !placements.length) {
            overlay.style.display = 'none';
            return;
        }

        const rect = canvas.getBoundingClientRect();
        const geometry = estimateBoardGeometry(canvas.width, canvas.height);
        const scaleX = rect.width / canvas.width;
        const scaleY = rect.height / canvas.height;
        const cellW = geometry.cellSize * scaleX;
        const cellH = geometry.cellSize * scaleY;
        const boardLeft = rect.left + geometry.boardStartX * scaleX;
        const boardTop = rect.top + geometry.boardStartY * scaleY;

        overlay.style.display = 'block';
        overlay.style.left = '0';
        overlay.style.top = '0';

        for (const placement of placements) {
            const color = PIECE_COLORS[placement.piece] || '#ffffff';
            for (const [row, col] of placement.cells) {
                const cell = document.createElement('div');
                cell.style.position = 'fixed';
                cell.style.left = `${boardLeft + col * cellW}px`;
                cell.style.top = `${boardTop + row * cellH}px`;
                cell.style.width = `${cellW}px`;
                cell.style.height = `${cellH}px`;
                cell.style.background = color;
                cell.style.opacity = placement.opacity;
                cell.style.border = `2px solid ${color}`;
                cell.style.boxShadow = `0 0 8px ${color}`;
                cell.style.boxSizing = 'border-box';
                overlay.appendChild(cell);
            }
        }
    }

    // Listen for messages from the bot/extension
    chrome.runtime.onMessage.addListener((request, sender, sendResponse) => {
        if (request.action === 'getGameState') {
            extractGameState()
                .then((state) => sendResponse({ success: true, state: state }))
                .catch((error) => sendResponse({ success: false, error: error.message }));
            return true;
        } else if (request.action === 'getBoardImage') {
            const canvas = findGameCanvas();
            if (canvas) {
                try {
                    sendResponse({
                        success: true,
                        image: canvas.toDataURL('image/png'),
                        width: canvas.width,
                        height: canvas.height
                    });
                } catch (error) {
                    requestVisibleTabImage().then(sendResponse);
                    return true;
                }
            } else {
                sendResponse({ success: false, error: 'Canvas not found' });
            }
        }
        return true;
    });

    // Expose function for manual extraction
    window.tetrBotExtractState = extractGameState;
    window.tetrBotGetCanvas = findGameCanvas;
    window.tetrBotDebugState = async function() {
        const state = await extractGameState();
        if (!state) {
            console.log('[TETR.IO Bot Helper] No state detected');
            return null;
        }

        console.log('[TETR.IO Bot Helper] Pieces', {
            currentPiece: state.currentPiece,
            currentPieceSource: state.currentPieceSource,
            holdPiece: state.holdPiece,
            holdAvailable: state.holdAvailable,
            nextQueue: state.nextQueue,
            source: state.source,
            geometry: state.geometry
        });
        console.table(state.board.map((row) => row.map((cell) => cell === 'empty' ? '.' : cell).join('')));
        return state;
    };

    async function publishGameState() {
        try {
            if (!document.hasFocus()) {
                return;
            }
            const state = await extractGameState();
            if (state && !state.stale) {
                chrome.runtime.sendMessage({ action: 'gameStateUpdate', state });
            }
        } catch (error) {
            hideRecommendationOverlay();
            chrome.runtime.sendMessage({
                action: 'gameStateError',
                error: error.message,
                capturedAt: Date.now()
            });
            console.warn('[TETR.IO Bot Helper] State publish failed:', error);
        }
    }

    setInterval(publishGameState, 1000);
    publishGameState();

    console.log('[TETR.IO Bot Helper] Extension loaded');
})();
