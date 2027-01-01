use std::collections::BTreeMap;

fn main() {
    let words = BTreeMap::from([(2, "from Rust"), (1, "hello")]);
    let sum: u32 = std::thread::spawn(|| (1..=100).sum()).join().unwrap();
    println!("{} {sum}", words.into_values().collect::<Vec<_>>().join(" "));
}
