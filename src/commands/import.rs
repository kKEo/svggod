//! `svggod import`: a Mermaid diagram as a native spec, to keep and change from then on.

use std::path::Path;

use serde_json::{Value, json};

use super::read_input;
use crate::envelope::{AppError, EXIT_OK, EXIT_OUTPUT, Output, head};
use crate::{mermaid, spec};

/// What the source says that the spec cannot, as data.
pub fn left_out(t: &mermaid::Translation) -> Value {
    Value::Array(t.left_out.iter().map(|l| json!({ "line": l.line, "what": l.what })).collect())
}

/// The same for a reader: one line, then one per thing left out.
pub fn summary(t: &mermaid::Translation) -> String {
    let mut s = String::from("Translated from Mermaid");
    match t.left_out.len() {
        0 => s.push_str("; nothing was left out.\n"),
        n => {
            s.push_str(&format!("; {n} thing{} left out:\n", if n == 1 { "" } else { "s" }));
            for l in &t.left_out {
                s.push_str(&format!("  line {}: {}\n", l.line, l.what));
            }
        }
    }
    s
}

pub fn run(file: &str, output: Option<&str>, force: bool) -> Result<Output, AppError> {
    let text = read_input(file)?;
    let t = mermaid::translate(&text, file)?;
    // The translation is only worth keeping when it is a spec that renders.
    let parsed = spec::parse(&t.doc)?;
    let yaml = mermaid::to_yaml(&t);
    let mut m = head("import", true);
    m.insert("from".into(), json!("mermaid"));
    m.insert("diagram".into(), t.doc["diagram"].clone());
    m.insert("title".into(), json!(parsed.title));
    m.insert("counts".into(), json!({ "nodes": parsed.nodes.len(), "edges": parsed.edges.len(), "groups": parsed.groups.len(), "notes": parsed.notes.len() }));
    m.insert("left_out".into(), left_out(&t));
    m.insert("spec".into(), t.doc.clone());
    m.insert("yaml".into(), json!(yaml));
    let text = match output {
        None => yaml,
        Some(out) => {
            if Path::new(out).exists() && !force {
                return Err(AppError::new(EXIT_OUTPUT, "output-exists", format!("{out} already exists; pass --force to replace it.")).path(out));
            }
            super::change::write(Path::new(out), &yaml)?;
            m.insert("outputs".into(), json!([{ "path": out, "bytes": yaml.len() }]));
            format!("Wrote {out} ({} bytes).\n\n{}", yaml.len(), summary(&t))
        }
    };
    Ok(Output { json: Value::Object(m), text, exit: EXIT_OK, raw: None })
}
