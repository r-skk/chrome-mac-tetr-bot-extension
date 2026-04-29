// background.js - TETR.IO Bot Helper Background Script
// Handles communication between content script and bot

// Store for game state
let cachedGameState = null;
let lastUpdate = 0;
let lastError = null;
let lastErrorAt = 0;

function isTetrIoUrl(url) {
    try {
        const hostname = new URL(url).hostname;
        return hostname === 'tetr.io' || hostname.endsWith('.tetr.io');
    } catch (error) {
        return false;
    }
}

// Listen for messages from content script
chrome.runtime.onMessage.addListener((request, sender, sendResponse) => {
    if (request.action === 'gameStateUpdate') {
        cachedGameState = request.state;
        lastUpdate = Date.now();
        lastError = null;
        lastErrorAt = 0;
        
        // Store in chrome.storage for persistence
        chrome.storage.local.set({
            gameState: request.state,
            lastUpdate: lastUpdate,
            lastError: null,
            lastErrorAt: 0
        });
        sendResponse({ success: true });
    } else if (request.action === 'gameStateError') {
        lastError = request.error || 'Unknown game state error';
        lastErrorAt = request.capturedAt || Date.now();
        chrome.storage.local.set({
            lastError: lastError,
            lastErrorAt: lastErrorAt
        });
        sendResponse({ success: true });
    } else if (request.action === 'captureVisibleTab') {
        if (!sender.tab || !isTetrIoUrl(sender.tab.url)) {
            sendResponse({ success: false, error: 'Screenshot requests are only allowed from TETR.IO tabs' });
            return true;
        }
        if (!sender.tab.active) {
            sendResponse({ success: false, error: 'TETR.IO tab is not active' });
            return true;
        }

        const windowId = sender.tab?.windowId;
        chrome.tabs.captureVisibleTab(windowId, { format: 'png' }, (image) => {
            if (chrome.runtime.lastError) {
                sendResponse({ success: false, error: chrome.runtime.lastError.message });
                return;
            }
            sendResponse({ success: true, image });
        });
        return true;
    }
    return true;
});

// Function to query game state from a tab
async function queryGameState(tabId) {
    try {
        const response = await chrome.tabs.sendMessage(tabId, { action: 'getGameState' });
        return response;
    } catch (error) {
        console.error('[TETR.IO Bot] Error querying game state:', error);
        return null;
    }
}

// Function to get board image from a tab
async function queryBoardImage(tabId) {
    try {
        const response = await chrome.tabs.sendMessage(tabId, { action: 'getBoardImage' });
        return response;
    } catch (error) {
        console.error('[TETR.IO Bot] Error querying board image:', error);
        return null;
    }
}

// Find TETR.IO tab
async function findTetrIoTab() {
    const tabs = await chrome.tabs.query({});
    const tetrTabs = tabs.filter(tab => tab.url && isTetrIoUrl(tab.url));
    const activeTab = tetrTabs.find(tab => tab.active);
    if (activeTab) return activeTab;

    return tetrTabs[0] || null;
}

// API for external bot to query state
chrome.runtime.onMessageExternal.addListener((request, sender, sendResponse) => {
    if (request.action === 'pollState') {
        findTetrIoTab().then(tab => {
            if (!tab) {
                sendResponse({
                    success: false,
                    error: 'TETR.IO tab not found',
                    state: cachedGameState,
                    lastUpdate: lastUpdate
                });
                return;
            }

            queryGameState(tab.id).then(response => {
                if (response && response.success) {
                    cachedGameState = response.state;
                    lastUpdate = Date.now();
                    chrome.storage.local.set({
                        gameState: cachedGameState,
                        lastUpdate: lastUpdate,
                        lastError: null,
                        lastErrorAt: 0
                    });
                } else if (response?.error) {
                    lastError = response.error;
                    lastErrorAt = Date.now();
                }

                sendResponse({
                    success: !!(response && response.success && response.state),
                    error: response?.error || lastError || (response?.success && !response.state ? 'No game state returned' : undefined),
                    state: cachedGameState,
                    lastUpdate: lastUpdate,
                    lastError: lastError,
                    lastErrorAt: lastErrorAt
                });
            });
        });
        return true;
    } else if (request.action === 'getImage') {
        // Get fresh image
        findTetrIoTab().then(tab => {
            if (tab) {
                queryBoardImage(tab.id).then(response => {
                    sendResponse(response);
                });
            } else {
                sendResponse({ success: false, error: 'TETR.IO tab not found' });
            }
        });
        return true; // Will respond async
    }
});

console.log('[TETR.IO Bot Helper] Background script loaded');
