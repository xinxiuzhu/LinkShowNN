// The HTTP fixture needs configuration data, not host command/state handlers.
#[path = "../../src/config/default_config.rs"]
mod default_config;
#[path = "../../src/config/model.rs"]
mod model;

pub use default_config::ResolverConfig;
