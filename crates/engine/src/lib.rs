pub mod calc;
pub mod clean;
pub mod io;
pub mod plugins;
pub mod presets;

pub use calc::{SourceContext, execute_calc};
pub use clean::{CleanOutcome, apply_cleaning_pipeline};
pub use io::{export_parquet_to_csv, load_aligned_series, load_scatter_sample, write_derived_parquet};
pub use plugins::{DiscoveredPlugin, discover_plugins, run_external_plugin};
pub use presets::{load_or_init_presets, match_column_hint, save_presets};
