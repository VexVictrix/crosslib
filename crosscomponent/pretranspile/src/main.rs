//! `crosscomponent-pretranspile IN.wasm OUT`: transpiles a component ahead of time, for
//! crosscomponent in browsers (see the library's docs).

use std::process::ExitCode;

fn main() -> ExitCode {
	let args: Vec<String> = std::env::args().skip(1).collect();
	let [input, output] = args.as_slice() else {
		eprintln!("usage: crosscomponent-pretranspile IN.wasm OUT");
		return ExitCode::from(2);
	};
	let run = || -> Result<(), String> {
		let bytes = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
		let out = crosscomponent_pretranspile::pretranspile(&bytes).map_err(|e| format!("{input}: {e}"))?;
		std::fs::write(output, out).map_err(|e| format!("{output}: {e}"))
	};
	match run() {
		Ok(()) => ExitCode::SUCCESS,
		Err(e) => {
			eprintln!("crosscomponent-pretranspile: {e}");
			ExitCode::FAILURE
		}
	}
}
