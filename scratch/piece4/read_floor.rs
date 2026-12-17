// piece 4 step B, step 3: native floor for the read core.
// For each line of read_calls.tsv (call_id, path, offset, limit):
//   std::fs::metadata (skip >= 50 MB) + std::fs::read_to_string +
//   lines().skip(offset-1).take(limit) window, 3 runs, median.
// Prints call_id,median_ms to stdout (CSV, no header).
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::time::Instant;

const MAX_BYTES: u64 = 50 * 1024 * 1024;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let input = args.get(1).cloned().unwrap_or_else(|| "scratch/piece4/read_calls.tsv".to_string());
    let file = fs::File::open(&input).expect("open tsv");
    let reader = BufReader::new(file);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in reader.lines() {
        let line = line.expect("read line");
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 4 {
            eprintln!("bad tsv line: {line}");
            continue;
        }
        let (call_id, path, offset_s, limit_s) = (f[0], f[1], f[2], f[3]);
        let offset: usize = offset_s.parse().expect("offset");
        let limit: usize = limit_s.parse().expect("limit");
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_file() || meta.len() >= MAX_BYTES {
            continue;
        }
        let mut times: [f64; 3] = [0.0; 3];
        let mut ok = true;
        for i in 0..3 {
            let t0 = Instant::now();
            // same shape as the node core: stat + read + lines window
            let result = fs::metadata(path).and_then(|_| {
                fs::read_to_string(path).map(|s| {
                    s.lines().skip(offset - 1).take(limit).count()
                })
            });
            times[i] = t0.elapsed().as_secs_f64() * 1000.0;
            if result.is_err() {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = times[1];
        writeln!(out, "{call_id},{median:.2}").expect("write");
    }
}