wit_bindgen::generate!({ path: "../wit", world: "bytes" });

use exports::test::fixtures::blob::Guest;
use test::fixtures::blob_host::transform;

struct Bytes;

impl Guest for Bytes {
	fn reverse(mut data: Vec<u8>) -> Vec<u8> {
		data.reverse();
		data
	}
	fn sum(data: Vec<u8>) -> u32 {
		data.iter().map(|&b| b as u32).sum()
	}
	fn via_host(data: Vec<u8>) -> Vec<u8> {
		transform(&data)
	}
	fn longest(xs: Vec<Vec<u8>>) -> Option<Vec<u8>> {
		xs.into_iter().max_by_key(|x| x.len())
	}
}

export!(Bytes);
