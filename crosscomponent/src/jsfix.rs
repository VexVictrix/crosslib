//! Workarounds for js-component-bindgen's generated JavaScript.

/// Gives each loop iteration its own resource bindings.
///
/// When an exported function returns several owned resources in a list, the generated
/// lifting code declares `var rscN` / `var handleN` inside the `for` loop, and each
/// resource's dispose closure captures them. `var` is function-scoped, so every closure
/// sees the *last* element: disposing the first drops the second's handle and the rest
/// leak. Turning those declarations into `let` inside loop bodies fixes it. The variables
/// are only used within the loop body, so the change is otherwise invisible.
pub fn fix_loop_closures(js: &str) -> String {
	let bytes = js.as_bytes();
	// Byte ranges of `for` loop bodies.
	let mut bodies = Vec::new();
	let mut i = 0;
	while let Some(found) = find_code(js, "for (", i) {
		i = found + 4;
		if found > 0 && is_ident(bytes[found - 1]) {
			continue;
		}
		let Some(close_paren) = matching(js, found + 4) else { continue };
		let mut j = close_paren + 1;
		while j < bytes.len() && bytes[j].is_ascii_whitespace() {
			j += 1;
		}
		if bytes.get(j) != Some(&b'{') {
			continue;
		}
		if let Some(end) = matching(js, j) {
			bodies.push((j, end));
		}
	}
	if bodies.is_empty() {
		return js.to_string();
	}

	let mut out = String::with_capacity(js.len());
	let mut last = 0;
	let mut k = 0;
	while let Some(found) = js[k..].find("var ").map(|p| p + k) {
		k = found + 4;
		if found > 0 && is_ident(bytes[found - 1]) {
			continue;
		}
		if !bodies.iter().any(|&(s, e)| s < found && found < e) {
			continue;
		}
		let name: String = js[found + 4..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
		let rest = &js[found + 4 + name.len()..];
		let numbered = |prefix: &str| {
			name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
		};
		if (numbered("rsc") || numbered("handle")) && rest.trim_start().starts_with('=') {
			out.push_str(&js[last..found]);
			out.push_str("let ");
			last = found + 4;
		}
	}
	out.push_str(&js[last..]);
	out
}

fn is_ident(b: u8) -> bool {
	b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Finds `needle` at or after `from`, outside strings and comments.
fn find_code(js: &str, needle: &str, from: usize) -> Option<usize> {
	let mut s = Scanner::new(js, from);
	while s.pos < js.len() {
		if js[s.pos..].starts_with(needle) {
			return Some(s.pos);
		}
		s.step();
	}
	None
}

/// Given the index of an opening `(`, `[` or `{`, the index of its matching closer.
fn matching(js: &str, open: usize) -> Option<usize> {
	let mut depth = 0usize;
	let mut s = Scanner::new(js, open);
	while s.pos < js.len() {
		let at = s.pos;
		match js.as_bytes()[at] {
			b'(' | b'[' | b'{' => depth += 1,
			b')' | b']' | b'}' => {
				depth -= 1;
				if depth == 0 {
					return Some(at);
				}
			}
			_ => {}
		}
		s.step();
	}
	None
}

/// Steps through JavaScript source a token at a time, skipping over string literals,
/// template literals (including `${}` holes) and comments as single steps.
struct Scanner<'a> {
	js: &'a [u8],
	pos: usize,
}

impl<'a> Scanner<'a> {
	fn new(js: &'a str, pos: usize) -> Self {
		Self { js: js.as_bytes(), pos }
	}

	fn step(&mut self) {
		let js = self.js;
		let start = self.pos;
		match js[start] {
			q @ (b'\'' | b'"') => {
				let mut i = start + 1;
				while i < js.len() && js[i] != q {
					i += if js[i] == b'\\' { 2 } else { 1 };
				}
				self.pos = i + 1;
			}
			b'`' => self.pos = skip_template(js, start + 1),
			b'/' if js.get(start + 1) == Some(&b'/') => {
				let mut i = start;
				while i < js.len() && js[i] != b'\n' {
					i += 1;
				}
				self.pos = i;
			}
			b'/' if js.get(start + 1) == Some(&b'*') => {
				let mut i = start + 2;
				while i + 1 < js.len() && !(js[i] == b'*' && js[i + 1] == b'/') {
					i += 1;
				}
				self.pos = i + 2;
			}
			_ => self.pos = start + 1,
		}
		self.pos = self.pos.min(js.len());
	}
}

/// Skips a template literal body starting just after its opening backquote.
fn skip_template(js: &[u8], mut i: usize) -> usize {
	while i < js.len() {
		match js[i] {
			b'\\' => i += 2,
			b'`' => return i + 1,
			b'$' if js.get(i + 1) == Some(&b'{') => {
				// Skip the expression inside `${ }`, which may itself contain strings and braces.
				let mut depth = 0usize;
				let mut s = Scanner { js, pos: i + 1 };
				while s.pos < js.len() {
					match js[s.pos] {
						b'{' => depth += 1,
						b'}' => {
							depth -= 1;
							if depth == 0 {
								break;
							}
						}
						_ => {}
					}
					s.step();
				}
				i = s.pos + 1;
			}
			_ => i += 1,
		}
	}
	js.len()
}

#[cfg(test)]
mod tests {
	use super::fix_loop_closures;

	#[test]
	fn loop_bindings_become_let() {
		let js = r#"
function split() {
  var handle1 = x;
  for (let i = 0; i < len4; i++) {
    var handle3 = get(i); var handle3Entry = e(handle3);
    var rsc2 = Object.create(C.prototype);
    rsc2[d] = function () { drop(handle3); log(`{${"}"}`, '}'); };
    // a } in a comment
  }
  var rsc5 = y;
}"#;
		let fixed = fix_loop_closures(js);
		assert!(fixed.contains("var handle1 = x;"), "{fixed}");
		assert!(fixed.contains("let handle3 = get(i); var handle3Entry"), "{fixed}");
		assert!(fixed.contains("let rsc2 = Object.create"), "{fixed}");
		assert!(fixed.contains("var rsc5 = y;"), "{fixed}");
		assert_eq!(fix_loop_closures("var a = 1;"), "var a = 1;");
	}
}
