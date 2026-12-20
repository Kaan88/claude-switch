//! Records what Claude Code draws, for Chat's screen fixtures, and checks after an update that
//! Chat still reads it. See README.md.
//!
//! recorder <script> <workdir> <cols> <rows> <outdir> [claude args...]
//! recorder compat [options]
//! recorder stream <script> <workdir> <outdir> [claude args...]
//! recorder names <claude.exe> [sdk.d.ts]
//! recorder stream-check <dir> [report.md]
//! recorder records <folder or transcript>...
//! recorder scrub <dir>...
mod compat;
mod json_check;
mod record;
mod records;
mod stream;
mod tui;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "compat") {
        std::process::exit(compat::main(&args[2..]));
    }
    if args.get(1).is_some_and(|a| a == "stream") {
        std::process::exit(stream::main(&args[2..]));
    }
    if args.get(1).is_some_and(|a| a == "names") {
        std::process::exit(json_check::names(&args[2..]));
    }
    if args.get(1).is_some_and(|a| a == "records") {
        std::process::exit(records::main(&args[2..]));
    }
    if args.get(1).is_some_and(|a| a == "scrub") {
        std::process::exit(record::scrub_main(&args[2..]));
    }
    if args.get(1).is_some_and(|a| a == "stream-check") {
        std::process::exit(json_check::stream_check(&args[2..]));
    }
    if args.len() < 6 {
        eprintln!(
            "recorder <script> <workdir> <cols> <rows> <outdir> [claude args...]\nrecorder compat [options]   (see README.md)"
        );
        std::process::exit(2);
    }
    record::main(&args);
}
