//! Plain text for bars that show a line as it is.

use crate::present::{Cell, Shape};

pub fn cell(cell: &Cell) -> String {
    let label = cell.label.replace(|c: char| c.is_control(), " ");
    let status = cell.status.name();
    match cell.shape {
        Shape::Chip => format!("{label} ({status})"),
        Shape::Circle => format!("\u{25cb} {label} ({status})"),
        Shape::Listing => label,
    }
}

pub fn line(cells: &[Cell]) -> String {
    cells.iter().map(cell).collect::<Vec<_>>().join("  ")
}
