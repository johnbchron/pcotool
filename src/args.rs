use clap::Parser;

/// Sync events from Planning Center Calendar into Asana tasks.
#[derive(Parser, Debug)]
pub struct Args {
  /// Compute and log the sync plan without making changes in Asana.
  #[arg(long)]
  pub dry_run: bool,
}
