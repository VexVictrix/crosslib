//! Browser backend. Not implemented yet: the plan (DESIGN.md) is to transpile components
//! with jco's js-component-bindgen and convert `Val`s to jco's JavaScript conventions.

use crate::{ComponentId, Config, Error, HostFn, InterfaceName, Val};
use std::collections::BTreeMap;

pub struct Runtime {
	config: Config,
}

fn unsupported<T>() -> Result<T, Error> {
	Err(Error::Unsupported("the browser backend is not implemented yet".into()))
}

impl Runtime {
	pub fn new(config: Config) -> Result<Self, Error> {
		Ok(Self { config })
	}

	pub fn config(&self) -> &Config {
		&self.config
	}

	pub async fn load(
		&mut self,
		_name: &str,
		_bytes: &[u8],
		_config: Config,
		_host: &BTreeMap<InterfaceName, BTreeMap<String, HostFn>>,
	) -> Result<ComponentId, Error> {
		unsupported()
	}

	pub async fn call(&mut self, _id: ComponentId, _iface: &str, _func: &str, _args: &[Val]) -> Result<Vec<Val>, Error> {
		unsupported()
	}

	pub fn unload(&mut self, id: ComponentId) -> Result<(), Error> {
		Err(Error::NoSuchComponent(id))
	}

	pub fn dependents(&self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		Err(Error::NoSuchComponent(id))
	}

	pub fn dependencies(&self, id: ComponentId) -> Result<Vec<ComponentId>, Error> {
		Err(Error::NoSuchComponent(id))
	}

	pub fn components(&self) -> Vec<ComponentId> {
		Vec::new()
	}

	pub fn exports(&self, id: ComponentId) -> Result<Vec<InterfaceName>, Error> {
		Err(Error::NoSuchComponent(id))
	}

	pub fn output(&self, id: ComponentId, _stderr: bool) -> Result<String, Error> {
		Err(Error::NoSuchComponent(id))
	}
}
