//! `paperless-harvest <paperless-ngx checkout> <out dir> [source rev]`
//!
//! Writes `ore-models.ndjson` and `ore-plain.ndjson` (regenerable, not
//! committed), `receipt-paperless.json` and `slag-klickwege-paperless.json`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use paperless_harvest::{harvest, receipt, slag};

fn write_json(path: &Path, v: &serde_json::Value) -> std::io::Result<()> {
    let mut s = serde_json::to_string_pretty(v).map_err(std::io::Error::other)?;
    s.push('\n');
    std::fs::write(path, s)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(checkout), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: paperless-harvest <paperless-ngx checkout> <out dir> [source rev]");
        return ExitCode::from(2);
    };
    let rev = args.next().unwrap_or_else(|| "unknown".to_string());
    let checkout = PathBuf::from(checkout);
    let src = checkout.join("src");
    let out = PathBuf::from(out);
    if !src.is_dir() {
        eprintln!("not a directory: {}", src.display());
        return ExitCode::from(2);
    }
    let h = harvest(&src);
    let written = std::fs::create_dir_all(&out)
        .and_then(|()| {
            std::fs::write(
                out.join("ore-models.ndjson"),
                ruff_python_spo::to_ndjson(&h.models),
            )
        })
        .and_then(|()| {
            std::fs::write(
                out.join("ore-plain.ndjson"),
                ruff_python_spo::to_ndjson(&h.plain),
            )
        })
        .and_then(|()| write_json(&out.join("receipt-paperless.json"), &receipt(&h, &rev)))
        .and_then(|()| write_json(&out.join("slag-klickwege-paperless.json"), &slag(&checkout)));
    if let Err(e) = written {
        eprintln!("write failed: {e}");
        return ExitCode::FAILURE;
    }
    println!("{}", receipt(&h, &rev));
    ExitCode::SUCCESS
}
