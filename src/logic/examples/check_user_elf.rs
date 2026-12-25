//! Host adapter for the same no_std parser used at kernel load time.
use std::io::{self, Read};
fn main() -> io::Result<()> {
    let mut bytes = Vec::new();
    io::stdin().read_to_end(&mut bytes)?;
    if let Err(error) = snake_logic::elf::user::parse(&bytes) {
        eprintln!("SnakeOS ELF rejected (errno {error})");
        std::process::exit(2);
    }
    Ok(())
}
