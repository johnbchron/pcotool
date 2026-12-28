use color_eyre::eyre::{Result, WrapErr};
use tracing_error::ErrorLayer;
use tracing_subscriber::{
  EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt,
};

/// The filter used when `RUST_LOG` is unset or empty.
const DEFAULT_DIRECTIVE: &str = "pcotool=debug";

pub fn setup_tracing() -> Result<()> {
  let env_filter = EnvFilter::builder()
    .with_default_directive(
      DEFAULT_DIRECTIVE
        .parse()
        .wrap_err("failed to parse default tracing directive")?,
    )
    .from_env_lossy();
  let env_filter_str = env_filter.to_string();
  let formatter = fmt::layer().with_target(false);

  tracing_subscriber::registry()
    .with(formatter)
    .with(env_filter)
    // captures span traces for color-eyre reports
    .with(ErrorLayer::default())
    .try_init()
    .wrap_err("failed to initialize tracing subscriber")?;

  tracing::debug!(env_filter = env_filter_str, "tracing setup");

  Ok(())
}
