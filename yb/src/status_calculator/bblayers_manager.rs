use bytebraise::evaluate::parse_config_file;
use bytebraise_datasmart::petgraph2::DataSmart;
use eyre::{WrapErr, eyre};
use std::collections::HashSet;
use std::path::Path;

use crate::data_model::Layer;
use crate::errors::YbResult;
use crate::util::paths::normalize_path;

pub struct BBLayersManager {}

impl BBLayersManager {}

pub fn read_bblayers<P: AsRef<Path>>(build_dir: P) -> YbResult<HashSet<Layer>> {
    let build_dir = build_dir.as_ref();
    let config = Path::new("conf/bblayers.conf");
    if !build_dir.join(config).is_file() {
        return Ok(HashSet::new());
    }

    let topdir = build_dir
        .canonicalize()
        .wrap_err_with(|| format!("failed to resolve build directory {}", build_dir.display()))?;
    let bblayers = topdir.join(config);
    let topdir = topdir
        .to_str()
        .ok_or_else(|| eyre!("build directory is not UTF-8"))?;

    let mut data = DataSmart::new();
    data.set_var("TOPDIR", topdir, false)
        .map_err(|error| eyre!(error.into_boxed_dyn_error()))?;
    parse_config_file(&bblayers, &mut data).map_err(|error| eyre!(error.into_boxed_dyn_error()))?;
    let layers = data
        .get_var("BBLAYERS", false, true, false)
        .map_err(|error| eyre!(error.into_boxed_dyn_error()))
        .wrap_err_with(|| format!("failed to expand BBLAYERS in {}", bblayers.display()))?
        .unwrap_or_default();

    Ok(layers
        .split_whitespace()
        .map(|layer| {
            let path = normalize_path(layer);
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            Layer { path, name }
        })
        .collect())
}

#[cfg(test)]
#[test]
fn reads_layers_from_the_build_directory_and_an_included_file() -> YbResult<()> {
    use std::fs;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let build = root.join("build");
    let conf = build.join("conf");
    fs::create_dir_all(&conf)?;
    fs::write(
        conf.join("bblayers.conf"),
        r#"
BBLAYERS ?= "${TOPDIR}/../sources/base"
include layers.inc
"#,
    )?;
    fs::write(
        conf.join("layers.inc"),
        r#"BBLAYERS:append = " ${TOPDIR}/../sources/extra""#,
    )?;

    let paths = read_bblayers(build)?
        .into_iter()
        .map(|layer| layer.path)
        .collect::<HashSet<_>>();
    assert_eq!(
        paths,
        HashSet::from([root.join("sources/base"), root.join("sources/extra")])
    );
    Ok(())
}
