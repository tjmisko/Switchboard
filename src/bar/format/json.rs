//! The JSON board for bars with no adapter of their own.

use crate::model::status::Tone;
use crate::present::{Cell, Shape};
use serde_json::{Value, json};

pub fn cell(cell: &Cell) -> Value {
    let status = (cell.shape != Shape::Listing).then(|| cell.status.name());
    json!({"selector": cell.selector, "label": cell.label, "status": status,
        "shape": cell.shape.name(), "clickable": cell.clickable,
        "tone": cell.status.tone().class(), "focused": cell.focused, "dim": cell.dim, "tooltip": cell.tooltip})
}

pub fn board(cells: &[Cell], up: bool, mode: &str) -> String {
    let attention = cells
        .iter()
        .filter(|cell| !cell.suspended && cell.status.tone() == Tone::Attention)
        .count();
    let count = cells
        .iter()
        .filter(|cell| cell.shape != Shape::Listing)
        .count();
    json!({"up": up, "count": count, "attention": attention, "mode": mode,
        "sessions": cells.iter().map(cell).collect::<Vec<_>>()})
    .to_string()
}
