//! The native engine binary: one JSON request on stdin, one JSON answer on stdout (see lib.rs for the tasks).
use std::io::{Read, Write};

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("read stdin");
    let out = shigeki_engine::handle(&input);
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(out.as_bytes()).unwrap();
    #[cfg(feature = "prof")]
    shigeki_engine::prof::imp::report();
    lock.write_all(b"
").unwrap();
}
