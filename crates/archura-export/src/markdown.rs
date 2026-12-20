use archura_core::{ArchuraDoc, Role, UiNode};

/// Extracts a clean semantic Markdown representation of an `ArchuraDoc`.
/// Redacted nodes are omitted or replaced with `[REDACTED]`.
/// Adjacent inline text spans on the same visual line (e.g. colored terminal runs or inline
/// links/bold spans) are kept together on a single line instead of shattering into paragraphs.
pub fn render_markdown(doc: &ArchuraDoc) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "<!-- Captured with Archura ({} · {}) -->",
        doc.manifest.app_name, doc.manifest.window_title
    ));
    lines.push(String::new());
    let mut last_text_y: Option<f32> = None;
    walk_md(&doc.root, 0, &mut last_text_y, &mut lines);
    lines.join("\n")
}

fn walk_md(node: &UiNode, depth: usize, last_text_y: &mut Option<f32>, out: &mut Vec<String>) {
    if node.states.redacted {
        *last_text_y = None;
        out.push("[REDACTED]".into());
        return;
    }

    if node.is_pixel_backed() {
        *last_text_y = None;
        let alt = node.display_text().unwrap_or(node.role.label());
        out.push(format!("![{alt}]({})", node.asset_id().unwrap_or("asset")));
        return;
    }

    if let Some(txt) = node.display_text() {
        match node.role {
            Role::Heading => {
                *last_text_y = None;
                out.push(format!("# {txt}"));
                out.push(String::new());
            }
            Role::Button => {
                *last_text_y = None;
                out.push(format!("[{txt}]"));
            }
            Role::Checkbox => {
                *last_text_y = None;
                let mark = if node.states.checked == Some(true) {
                    "x"
                } else {
                    " "
                };
                out.push(format!("- [{mark}] {txt}"));
            }
            Role::ListItem | Role::TreeItem | Role::MenuItem => {
                *last_text_y = None;
                let indent = "  ".repeat(depth.saturating_sub(2).min(4));
                out.push(format!("{indent}- {txt}"));
            }
            Role::Tab => {
                *last_text_y = None;
                if node.states.selected {
                    out.push(format!("**[{txt}]**"));
                } else {
                    out.push(format!("({txt})"));
                }
            }
            Role::Text if node.children.is_empty() => {
                let y = node.bounds.y;
                if let Some(prev_y) = *last_text_y
                    && (y - prev_y).abs() <= 4.0
                    && let Some(last) = out.last_mut()
                {
                    // Same visual line: append cleanly without inserting bogus paragraph breaks!
                    let needs_space = !last.is_empty()
                        && !last.ends_with(char::is_whitespace)
                        && !txt.starts_with(char::is_whitespace);
                    if needs_space {
                        last.push(' ');
                    }
                    last.push_str(txt);
                } else {
                    out.push(txt.to_string());
                }
                *last_text_y = Some(y);
            }
            Role::Input => {
                *last_text_y = None;
                out.push(format!("`{txt}`"));
            }
            _ if node.children.is_empty() => {
                *last_text_y = None;
                out.push(txt.to_string());
            }
            _ => {}
        }
    }

    for child in &node.children {
        walk_md(child, depth + 1, last_text_y, out);
    }
}
