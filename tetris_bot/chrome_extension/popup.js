// popup.js - TETR.IO Bot Helper Popup Script

document.addEventListener('DOMContentLoaded', async () => {
    const statusEl = document.getElementById('status');
    const gameStatusEl = document.getElementById('gameStatus');
    const currentPieceEl = document.getElementById('currentPiece');
    const holdPieceEl = document.getElementById('holdPiece');
    const decisionBoxEl = document.getElementById('decisionBox');
    const bestActionEl = document.getElementById('bestAction');
    const bestPieceEl = document.getElementById('bestPiece');
    const bestMetaEl = document.getElementById('bestMeta');
    const scoreEl = document.getElementById('score');
    const levelEl = document.getElementById('level');
    const linesEl = document.getElementById('lines');
    const refreshBtn = document.getElementById('refreshBtn');
    const errorEl = document.getElementById('error');

    // Find TETR.IO tab
    async function findTetrIoTab() {
        const tabs = await chrome.tabs.query({});
        const tetrTabs = tabs.filter((tab) => {
            try {
                const hostname = new URL(tab.url || '').hostname;
                return hostname === 'tetr.io' || hostname.endsWith('.tetr.io');
            } catch (error) {
                return false;
            }
        });
        return tetrTabs.find((tab) => tab.active) || tetrTabs[0] || null;
    }

    async function getCachedState() {
        return chrome.storage.local.get(['gameState', 'lastUpdate', 'lastError', 'lastErrorAt']);
    }

    // Query game state
    async function queryGameState(tab) {
        try {
            const response = await chrome.tabs.sendMessage(tab.id, { action: 'getGameState' });
            return response;
        } catch (error) {
            console.error('Error querying game state:', error);
            return { success: false, error: error.message };
        }
    }

    // Update UI with game state
    function updateUI(state) {
        if (!state) {
            statusEl.textContent = 'Not connected';
            statusEl.className = 'status inactive';
            return;
        }

        statusEl.textContent = state.isActive ? 'Game Active' : 'No Game';
        statusEl.className = state.isActive ? 'status active' : 'status inactive';

        gameStatusEl.textContent = state.isActive ? 'Playing' : 'Idle';
        currentPieceEl.textContent = state.currentPiece || '-';
        holdPieceEl.textContent = `${state.holdPiece || '-'}${state.holdAvailable === false ? ' (locked)' : ''}`;
        updateRecommendationUI(state.recommendation);
        scoreEl.textContent = state.score?.toLocaleString() || '0';
        levelEl.textContent = state.level || '1';
        linesEl.textContent = state.lines || '0';
    }

    function pieceColor(piece) {
        return {
            I: '#00f0f0',
            O: '#f0f000',
            T: '#a000f0',
            S: '#00f000',
            Z: '#f00000',
            J: '#0000f0',
            L: '#f0a000'
        }[piece] || '#ffffff';
    }

    function updateRecommendationUI(recommendation) {
        if (!recommendation) {
            decisionBoxEl.style.opacity = '0.65';
            bestActionEl.textContent = '-';
            bestPieceEl.textContent = '-';
            bestPieceEl.style.color = '#ffffff';
            bestMetaEl.textContent = 'No placement available';
            return;
        }

        decisionBoxEl.style.opacity = '1';
        bestActionEl.textContent = recommendation.action || 'Direct';
        bestPieceEl.textContent = recommendation.piece || '-';
        bestPieceEl.style.color = pieceColor(recommendation.piece);
        const col = Number.isFinite(recommendation.column) ? recommendation.column + 1 : '-';
        const holdText = recommendation.hold ? ` · Hold ${recommendation.hold.piece}` : '';
        bestMetaEl.textContent = `Column ${col} · Cold Clear${holdText}`;
    }

    // Refresh state
    async function refresh({ live = false } = {}) {
        errorEl.textContent = '';

        const cached = await getCachedState();
        if (!live && cached.gameState?.recommendation) {
            updateUI(cached.gameState);
            if (cached.lastError) {
                errorEl.textContent = cached.lastError;
            }
            return;
        }

        const tab = await findTetrIoTab();
        if (!tab) {
            errorEl.textContent = 'TETR.IO tab not found';
            statusEl.textContent = 'Tab not found';
            statusEl.className = 'status inactive';
            return;
        }

        const response = await queryGameState(tab);
        if (response && response.success && response.state) {
            updateUI(response.state);
            if (response.state.warning) {
                errorEl.textContent = response.state.warning;
            }
        } else {
            if (cached.gameState) {
                updateUI(cached.gameState);
            }
            errorEl.textContent = response?.error || cached.lastError || 'Failed to get game state';
        }
    }

    // Event listeners
    refreshBtn.addEventListener('click', () => refresh({ live: true }));

    // Initial refresh
    await refresh();

    // Auto-refresh every 2 seconds
    setInterval(refresh, 2000);
});
