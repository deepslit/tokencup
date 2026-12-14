use std::path::Path;

use tokencup_pricing::{fetch_models_dev, PriceTable};

fn main() -> anyhow::Result<()> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/prices.json");
    let mut bundled = PriceTable::load(&path)?;
    bundled.refresh_bundled(fetch_models_dev()?);
    bundled.save(path)
}
