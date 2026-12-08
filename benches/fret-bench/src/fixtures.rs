use std::ops::Range;

pub const PAGE_CARDS: usize = 64;
pub const PAGE_COLUMNS: usize = 4;
pub const PAGE_SIZE: [u32; 2] = [960, 768];
pub const CARD_SIZE: [f32; 2] = [232.0, 44.0];
pub const ROW_HEIGHT: f32 = 24.0;
pub const WIRE_COUNT: usize = 1000;
pub const SCROLL_STEP: f64 = 29.0;
pub const GRID_FILL: [u8; 3] = [35, 50, 75];

pub fn page_label(index: usize) -> String {
    format!("Channel {index:02} ready for monitoring")
}

pub fn row_label(index: usize) -> String {
    format!("Message {index}")
}

pub fn row_window(offset: f32, height: f32, rows: usize) -> Range<usize> {
    let start = (offset / ROW_HEIGHT).floor() as usize;
    let end = ((offset + height) / ROW_HEIGHT).ceil() as usize;
    start.min(rows)..end.min(rows)
}

pub fn wire_points(index: usize, frame: usize) -> [[f32; 2]; 4] {
    let x = (index % 10) as f32 * 88.0 + 4.0;
    let y = (index / 10) as f32 * 7.0 + 12.0;
    let shift = (frame % 8) as f32;
    [
        [x, y],
        [x + 18.0, y - 10.0],
        [x + 38.0, y + 22.0],
        [x + 72.0, y + shift],
    ]
}
