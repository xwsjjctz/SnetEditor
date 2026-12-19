//! Re-encode a same-size plaintext edit back into an encrypted UWin project file.
use std::{env, fs};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut a = env::args().skip(1);
    let (template, plain, out) = match (a.next(), a.next(), a.next()) {
        (Some(x), Some(y), Some(z)) => (x, y, z),
        _ => return Err("usage: zz_reencode <template> <plaintext> <output>".into()),
    };
    let t = fs::read(&template)?;
    let p = fs::read(&plain)?;
    let e = snet_protocol::blackbox::reencode_project_file(&t, &p)?;
    fs::write(&out, &e)?;
    println!("wrote {} bytes (plaintext {} bytes)", e.len(), p.len());
    Ok(())
}
