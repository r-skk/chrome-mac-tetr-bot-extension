// TETR.IO Inspect Mode Script
// Run this in Chrome DevTools Console while on tetr.io

// Quick extract function
function tetrExtract() {
    const canvases = document.querySelectorAll('canvas');
    const canvas = Array.from(canvases).find(c => c.width > 200 && c.height > 400);
    if (!canvas) return console.error('Canvas not found');
    
    const ctx = canvas.getContext('2d');
    const w = canvas.width, h = canvas.height;
    
    // Board region (calibrated for default view)
    const cellSize = Math.floor(w / 20);
    const boardX = Math.floor(w * 0.15);
    const boardY = Math.floor(h * 0.1);
    
    console.log(`Canvas: ${w}x${h}, Cell: ${cellSize}px, Board: (${boardX}, ${boardY})`);
    
    // Sample board
    const board = [];
    for (let row = 0; row < 20; row++) {
        const rowData = [];
        for (let col = 0; col < 10; col++) {
            const x = boardX + col * cellSize + Math.floor(cellSize/2);
            const y = boardY + row * cellSize + Math.floor(cellSize/2);
            const [r,g,b] = ctx.getImageData(x, y, 1, 1).data;
            rowData.push(classify(r,g,b));
        }
        board.push(rowData.join(' '));
    }
    console.log('\nBoard:\n   0123456789');
    board.forEach((row, i) => console.log(`${i.toString().padStart(2,'0')} ${row}`));
    
    return { canvas, w, h, cellSize, boardX, boardY };
}

function classify(r, g, b) {
    if (r < 30 && g < 30 && b < 30) return '.';
    const br = (r+g+b)/3;
    if (br < 80) return '.';
    const max = Math.max(r,g,b), min = Math.min(r,g,b);
    const sat = max === 0 ? 0 : (max-min)/max;
    if (sat < 0.2) return br > 150 ? 'G' : '.';
    const hue = rgbToHue(r,g,b);
    if (hue >= 345 || hue <= 15) return 'Z';
    if (hue >= 16 && hue <= 45) return 'L';
    if (hue >= 46 && hue <= 75) return 'O';
    if (hue >= 76 && hue <= 150) return 'S';
    if (hue >= 151 && hue <= 195) return 'I';
    if (hue >= 196 && hue <= 265) return 'J';
    if (hue >= 266 && hue <= 344) return 'T';
    return '.';
}

function rgbToHue(r, g, b) {
    r/=255; g/=255; b/=255;
    const max = Math.max(r,g,b), min = Math.min(r,g,b);
    const delta = max - min;
    if (delta === 0) return 0;
    let h = 0;
    if (max === r) h = 60 * (((g-b)/delta) % 6);
    else if (max === g) h = 60 * (((b-r)/delta) + 2);
    else h = 60 * (((r-g)/delta) + 4);
    return h < 0 ? h + 360 : h;
}

// Auto-run
console.log('%c TETR.IO Inspector ', 'background: #00f0f0; color: #000; font-weight: bold');
tetrExtract();

console.log('\nAvailable commands:');
console.log('  tetrExtract() - Full board dump');
console.log('  tetrBoard()   - Compact board view');
console.log('  tetrPixel(x,y) - Sample pixel at x,y');

// Compact view
function tetrBoard() {
    const cvs = document.querySelectorAll('canvas');
    const canvas = Array.from(cvs).find(c => c.width > 200 && c.width < 3000);
    if (!canvas) return console.error('Canvas not found');
    const ctx = canvas.getContext('2d');
    const w = canvas.width, cs = Math.floor(w/20), bx = Math.floor(w*0.15), by = Math.floor(h*0.1);
    const h = canvas.height;
    let out = '';
    for (let row = 0; row < 20; row++) {
        for (let col = 0; col < 10; col++) {
            const [r,g,b] = ctx.getImageData(bx + col*cs + cs/2, by + row*cs + cs/2, 1, 1).data;
            out += classify(r,g,b);
        }
        console.log(out);
        out = '';
    }
}

// Sample pixel
function tetrPixel(x, y) {
    const cvs = document.querySelectorAll('canvas');
    const canvas = Array.from(cvs).find(c => c.width > 200 && c.height > 400);
    if (!canvas) return console.error('Canvas not found');
    const ctx = canvas.getContext('2d');
    const [r,g,b,a] = ctx.getImageData(x, y, 1, 1).data;
    console.log(`Pixel (${x},${y}): RGBA(${r},${g},${b},${a}) = ${classify(r,g,b)}`);
}