use std::io::{self, BufRead, Write};

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let result = match line {
            Ok(input) => castcorder_native::native_control(&input),
            Err(error) => format!(
                "{{\"ok\":false,\"error\":{}}}",
                serde_json::to_string(&error.to_string())
                    .unwrap_or_else(|_| "\"stdin error\"".to_owned())
            ),
        };
        if writeln!(stdout, "{result}")
            .and_then(|_| stdout.flush())
            .is_err()
        {
            break;
        }
    }
}
