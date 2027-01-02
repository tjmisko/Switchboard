//! Polybar status line.

use crate::bar::palette;
use crate::model::status::Status;
use crate::present::{Cell, Shape};

pub fn cell(cell: &Cell) -> String {
    let colour = palette::colour(if cell.dim {
        Status::Unknown
    } else {
        cell.status
    });
    let label: String = cell
        .label
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(24)
        .collect();
    let label = label.replace('%', "%%");
    let mut text = match cell.shape {
        Shape::Chip => format!("%{{F{colour}}}\u{25cf}%{{F-}} {label}"),
        Shape::Circle => format!("%{{F{colour}}}\u{25cb}%{{F-}} {label}"),
        Shape::Listing => format!("%{{F{colour}}}{label}%{{F-}}"),
    };
    if cell.focused {
        text = format!("%{{u{}}}%{{+u}}{text}%{{-u}}", palette::FOCUS);
    }
    if !cell.clickable {
        return text;
    }
    let command = format!("switchboard focus {}", cell.selector).replace(':', "\\:");
    format!("%{{A1:{command}:}}{text}%{{A}}")
}

pub fn line(cells: &[Cell]) -> String {
    cells.iter().map(cell).collect::<Vec<_>>().join("  ")
}
