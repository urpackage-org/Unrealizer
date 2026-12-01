//! `unpack`: extract a UMOD container (`.umod`, `.ut4mod`, console `.umd`).

use std::path::Path;

use anyhow::Context;
use unrealizer_core::archive::umod::{extract_all, read_umod};

pub fn run(container: &Path, output: &Path, list_only: bool) -> anyhow::Result<()> {
    let data =
        std::fs::read(container).with_context(|| format!("cannot read {}", container.display()))?;
    let umod = read_umod(&data).with_context(|| {
        format!(
            "{} is not a UMOD container (.umod, .ut4mod or .umd). Run `unrealizer scan` on it to see what it is.",
            container.display()
        )
    })?;
    if list_only {
        for e in &umod.entries {
            println!("{:>10}  {}", e.size, e.name);
        }
        println!("{} files", umod.entries.len());
        return Ok(());
    }
    let written = extract_all(&data, &umod, output).with_context(|| {
        format!(
            "could not unpack into {} (files that already exist are never overwritten)",
            output.display()
        )
    })?;
    println!("Unpacked {} files into {}", written.len(), output.display());
    println!("Next: unrealizer scan {}", output.display());
    Ok(())
}
