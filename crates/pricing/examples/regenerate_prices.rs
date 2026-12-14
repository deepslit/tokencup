use std::fs::File;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use tokencup_pricing::PriceTable;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/prices.json");
    #[cfg(feature = "net")]
    if args.len() == 0 {
        return tokencup_pricing::fetch_models_dev()?.save(path);
    }
    let source = args
        .next()
        .context("provide the downloaded models.dev API JSON path")?;
    ensure!(args.next().is_none(), "expected a single JSON path");
    let prices = PriceTable::from_models_dev(File::open(source)?)?;
    prices.save(path)
}
