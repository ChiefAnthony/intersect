use rune::{El, col, row, text};
use rune_kit::Kit;

use crate::theme;

/// Lightweight block Markdown renderer supporting headings (`#`, `##`, `###`),
/// bullet lists (`- `, `* `), fenced code blocks (```` ``` ````), and paragraphs.
pub fn markdown_view(markdown: &str, k: &Kit) -> El {
    let mut root = col().w_full().gap(8.0);
    let mut in_code = false;
    let mut code_lines: Vec<&str> = Vec::new();
    let mut para_lines: Vec<&str> = Vec::new();

    let flush_para = |root: El, para_lines: &mut Vec<&str>| -> El {
        if para_lines.is_empty() {
            return root;
        }
        let body = para_lines.join(" ");
        para_lines.clear();
        root.child(
            text(body)
                .w_full()
                .wrap()
                .font(theme::body_style(k))
                .color(theme::text_primary()),
        )
    };

    let flush_code = |root: El, code_lines: &mut Vec<&str>| -> El {
        if code_lines.is_empty() {
            return root;
        }
        let code = code_lines.join("\n");
        code_lines.clear();
        root.child(
            col()
                .w_full()
                .padding(12.0)
                .radius(6.0)
                .fill(theme::code_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text(code)
                        .w_full()
                        .font(theme::mono_style(k))
                        .color(theme::text_primary()),
                ),
        )
    };

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            if in_code {
                root = flush_code(root, &mut code_lines);
                in_code = false;
            } else {
                root = flush_para(root, &mut para_lines);
                in_code = true;
            }
            continue;
        }

        if in_code {
            code_lines.push(raw_line);
            continue;
        }

        if trimmed.is_empty() {
            root = flush_para(root, &mut para_lines);
            continue;
        }

        if let Some(heading) = trimmed.strip_prefix("### ") {
            root = flush_para(root, &mut para_lines);
            root = root.child(
                text(heading)
                    .w_full()
                    .wrap()
                    .font(theme::heading_style(k))
                    .color(theme::text_primary()),
            );
        } else if let Some(heading) = trimmed.strip_prefix("## ") {
            root = flush_para(root, &mut para_lines);
            root = root.child(
                text(heading)
                    .w_full()
                    .wrap()
                    .font(theme::title_style(k))
                    .color(theme::text_primary()),
            );
        } else if let Some(heading) = trimmed.strip_prefix("# ") {
            root = flush_para(root, &mut para_lines);
            root = root.child(
                text(heading)
                    .w_full()
                    .wrap()
                    .font(theme::title_style(k))
                    .color(theme::text_primary()),
            );
        } else if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            root = flush_para(root, &mut para_lines);
            root = root.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        text("•")
                            .font(theme::body_style(k))
                            .color(theme::accent_color()),
                    )
                    .child(
                        text(item)
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap()
                            .font(theme::body_style(k))
                            .color(theme::text_primary()),
                    ),
            );
        } else {
            para_lines.push(trimmed);
        }
    }

    if in_code {
        root = flush_code(root, &mut code_lines);
    }
    flush_para(root, &mut para_lines)
}
