//! Electuary server: follows a trusted Scruple node and serves compact block filters, blocks and
//! one live stream that is identical for every client.

fn main() {
    println!("electuary {}", env!("CARGO_PKG_VERSION"));
}
