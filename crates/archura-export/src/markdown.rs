use archura_core::{ArchuraDoc, Role, UiNode};

/// Extracts a clean semantic Markdown representation of an `ArchuraDoc`.
/// Redacted nodes are omitted or replaced with `[REDACTED]`.
pub fn render_markdown(doc: &ArchuraDoc) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "<!-- Captured with Archura ({} · {}) -->",
        doc.manifest.app_name, doc.manifest.window_title
    ));
    lines.push(String::new());
    walk_md(&doc.root, 0, &mut lines);
    lines.join("\n")
}

fn walk_md(node: &UiNode, depth: usize, out: &mut Vec<String>) {
    if node.states.redacted {
        out.push("[REDACTED]".into());
        return;
    }

    if node.is_pixel_backed() {
        let alt = node.display_text().unwrap_or(node.role.label());
        out.push(format!("![{alt}]({})", node.asset_id().unwrap_or("asset")));
        return;
    }

    if let Some(txt) = node.display_text() {
        match node.role {
            Role::Heading => {
                out.push(format!("# {txt}"));
                out.push(String::new());
            }
            Role::Button => out.push(format!("[{txt}]")),
            Role::Checkbox => {
                let mark = if node.states.checked == Some(true) {
                    "x"
                } else {
                    " "
                };
                out.push(format!("- [{mark}] {txt}"));
            }
            Role::ListItem | Role::TreeItem | Role::MenuItem => {
                let indent = "  ".repeat(depth.saturating_sub(2).min(4));
                out.push(format!("{indent}- {txt}"));
            }
            Role::Tab => {
                if node.states.selected {
                    out.push(format!("**[{txt}]**"));
                } else {
                    out.push(format!("({txt})"));
                }
            }
            Role::Text if node.children.is_empty() => {
                out.push(txt.to_string());
                out.push(String::new());
            }
            Role::Input => out.push(format!("`{txt}`")),
            _ if node.children.is_empty() => out.push(txt.to_string()),
            _ => {}
        }
    }

    for child in &node.children {
        walk_md(child, depth + 1, out);
    }
}
