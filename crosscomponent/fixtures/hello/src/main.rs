//! A plain WASI command: prints its arguments and an environment variable.
fn main() {
	let args: Vec<String> = std::env::args().skip(1).collect();
	println!("hello from wasi: {}", args.join(" "));
	eprintln!("GREETING={}", std::env::var("GREETING").unwrap_or_default());
}
