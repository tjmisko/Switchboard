//! Waybar slots, bars and dots.

use crate::bar::card::{Card, Missing};
use crate::bar::palette;
use crate::model::status::Status;
use crate::present::{Cell, Shape, fit};
use serde_json::json;

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn slot_width() -> f64 {
    std::env::var("SWITCHBOARD_BAR_WIDTH")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.)
        .unwrap_or(1400.)
}

pub(crate) fn also_suspended(cell: &Cell) -> bool {
    cell.suspended && cell.status != Status::Suspended
}

fn classes(cell: &Cell) -> Vec<&'static str> {
    let tone = cell.status.tone().class();
    let mut classes = vec![tone];
    if cell.status.name() != tone {
        classes.push(cell.status.name());
    }
    if cell.shape != Shape::Chip {
        classes.push(cell.shape.name());
    }
    if cell.focused {
        classes.push("focused");
    }
    if cell.stale {
        classes.push("stale");
    }
    if also_suspended(cell) {
        classes.push("suspended");
    }
    if cell.remote {
        classes.push("remote");
    }
    classes
}

fn markup(cell: &Cell) -> String {
    Card::of(cell, Missing::Show).markup()
}

fn name_markup(cell: &Cell, label: &str) -> String {
    let split = cell.project.chars().count();
    let prefix: String = label.chars().take(split).collect();
    let tail: String = label.chars().skip(split).collect();
    format!(
        "<span size='90%'><b>{}</b>{}</span>",
        escape(&prefix),
        escape(&tail)
    )
}

pub fn slots(cells: &[Cell], width: f64) -> Vec<String> {
    let shown = &cells[..cells.len().min(10)];
    let labels: Vec<String> = shown
        .iter()
        .map(|cell| match cell.shape {
            Shape::Circle => "\u{25cf}".to_owned(),
            Shape::Chip | Shape::Listing => cell.label.clone(),
        })
        .collect();
    let mut slots: Vec<String> = shown
        .iter()
        .zip(fit(&labels, width))
        .map(|(cell, label)| {
            let classes = classes(cell);
            let text = if cell.shape == Shape::Circle {
                let colour = palette::colour(cell.status);
                format!("<span foreground='{colour}'>{label}</span>")
            } else {
                name_markup(cell, &label)
            };
            json!({"text": text,
                "tooltip": markup(cell), "class": classes, "alt": classes[0], "selector": cell.selector})
            .to_string()
        })
        .collect();
    slots.resize(10, json!({"text":"", "class":["empty"]}).to_string());
    slots
}
