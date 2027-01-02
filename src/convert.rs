//! `stewdio convert`: .rbxl <-> .rbxlx and .rbxm <-> .rbxmx, without a project.
use clap::Args;
use std::fs;
use std::path::PathBuf;

use crate::error::*;
use crate::{commands, rbxl, rbxlx, ui};

#[derive(Args)]
pub struct ConvertArgs {
    /// .rbxl, .rbxlx, .rbxm or .rbxmx
    pub input: PathBuf,
    /// Output file (default: the input with the opposite format's extension)
    pub output: Option<PathBuf>,
    /// Replace the output if it already exists
    #[arg(long)]
    pub overwrite: bool,
}

fn fail(msg: impl Into<String>) -> CliError {
    CliError::new(GENERAL, msg)
}

pub fn run(a: ConvertArgs) -> CliResult<()> {
    let ext = |p: &PathBuf| p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let from = ext(&a.input);
    let output = match a.output {
        Some(o) => o,
        None => a.input.with_extension(match from.as_str() {
            "rbxl" => "rbxlx",
            "rbxlx" => "rbxl",
            "rbxm" => "rbxmx",
            "rbxmx" => "rbxm",
            _ => return Err(CliError::new(UNSUPPORTED, "Supported: .rbxl, .rbxlx, .rbxm, .rbxmx")),
        }),
    };
    let to = ext(&output);
    let model = matches!(to.as_str(), "rbxm" | "rbxmx");
    if !model && !matches!(to.as_str(), "rbxl" | "rbxlx") {
        return Err(CliError::new(UNSUPPORTED, "The output must end in .rbxl, .rbxlx, .rbxm or .rbxmx"));
    }
    if output.exists() && !a.overwrite {
        return Err(fail(format!("{} already exists (use --overwrite)", output.display())));
    }
    let data = fs::read(&a.input).map_err(|e| fail(format!("cannot read {}: {e}", a.input.display())))?;
    let decoded = commands::decode_bytes(&data)?;
    for w in &decoded.warnings {
        ui::warning(w);
    }
    let bytes = if to.ends_with('x') {
        rbxlx::encode(&decoded.roots).map_err(fail)?.into_bytes()
    } else {
        let encoded = rbxl::encode(&decoded.roots, !model, rbxl::Compression::Auto).map_err(fail)?;
        for w in &encoded.warnings {
            ui::warning(w);
        }
        encoded.bytes
    };
    fs::write(&output, bytes)?;
    ui::success(&format!("Wrote {}", output.display()));
    Ok(())
}
