// SPDX-License-Identifier: GPL-3.0-only

//! Georeferencing kept beside a GeoTIFF instead of in its tags.
//!
//! C++ TauDEM opens rasters through GDAL, which takes the geotransform from
//! the first of these that gives one: the `GeoTransform` of `.aux.xml`, the
//! TIFF tags, a MapInfo `.tab` file, a world file. Terrio reads the tags and
//! the CRS of `.aux.xml`; this module adds the rest.

use std::path::{Path, PathBuf};

use crate::io::Result;

/// The geotransform GDAL would take from a file beside the GeoTIFF at `path`,
/// or `None` when its own tags (or nothing) give it.
///
/// `internal` tells whether the tags hold a geotransform. Without one, a
/// sidecar that is present but unusable (unreadable, incomplete or invalid)
/// is an error: continuing on the unit-pixel grid would give wrong cell sizes
/// and locations. With one, the tags are used, as GDAL ignores such a sidecar.
pub fn external_geo_transform(path: &Path, internal: bool) -> Result<Option<[f64; 6]>> {
    if terrio::config::sidecars_disabled() || !path.is_file() {
        return Ok(None);
    }
    // Why the first sidecar found could not be used.
    let mut unusable: Option<String> = None;

    let mut pam = path.as_os_str().to_owned();
    pam.push(".aux.xml");
    let pam = PathBuf::from(pam);
    if pam.is_file() {
        match read(&pam) {
            Ok(xml) => match pam_geo_transform(&xml) {
                Some(Some(text)) => match parse_pam_geo_transform(text) {
                    Some(transform) => return Ok(Some(transform)),
                    None => unusable = Some(invalid(&pam)),
                },
                Some(None) => {}
                None => {
                    unusable = Some(format!(
                        "{} is not a complete PAM XML document",
                        pam.display()
                    ))
                }
            },
            Err(error) => unusable = Some(error.to_string()),
        }
    }
    if internal {
        return Ok(None);
    }

    if let Some(tab) = sibling(path, "tab")? {
        match read(&tab) {
            Ok(text) if has_tab_control_points(&text) => {
                return Err(format!(
                    "{} has no internal geotransform and is georeferenced by {}, which is not supported; \
                     write the georeferencing into the GeoTIFF (for example with gdal_translate)",
                    path.display(),
                    tab.display()
                )
                .into());
            }
            Ok(_) => {}
            Err(error) => unusable = unusable.or_else(|| Some(error.to_string())),
        }
    }

    for extension in world_file_extensions(path) {
        if let Some(world) = sibling(path, &extension)? {
            match read(&world) {
                Ok(text) => match parse_world_file(&text) {
                    Some(transform) => return Ok(Some(transform)),
                    None => unusable = unusable.or_else(|| Some(invalid(&world))),
                },
                Err(error) => unusable = unusable.or_else(|| Some(error.to_string())),
            }
        }
    }
    match unusable {
        Some(reason) => Err(format!(
            "{} has no internal geotransform and {reason}",
            path.display()
        )
        .into()),
        None => Ok(None),
    }
}

fn invalid(sidecar: &Path) -> String {
    format!("{} does not hold a valid one", sidecar.display())
}

fn read(path: &Path) -> Result<String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("reading {}: {error}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// GDAL's world file extensions, in its order: `.tfw` for `.tif` and `.tiff`
/// (first and last letter, then `w`), `.tifw` or `.tiffw`, and `.wld`.
fn world_file_extensions(path: &Path) -> Vec<String> {
    let mut extensions = Vec::new();
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        let extension = extension.to_ascii_lowercase();
        let mut letters = extension.chars();
        if let (Some(first), Some(last)) = (letters.next(), letters.next_back()) {
            extensions.push(format!("{first}{last}w"));
            extensions.push(format!("{extension}w"));
        }
    }
    extensions.push("wld".into());
    extensions
}

/// The file beside `path` with this extension. GDAL compares the names
/// without regard to case, also on case-sensitive file systems.
fn sibling(path: &Path, extension: &str) -> Result<Option<PathBuf>> {
    for extension in [extension.to_owned(), extension.to_ascii_uppercase()] {
        let candidate = path.with_extension(extension);
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
    }
    let wanted = path.with_extension(extension);
    let Some(wanted) = wanted.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    // A directory that can be traversed but not listed is searched by name only.
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Ok(None);
    };
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|entry| {
            entry
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                && entry.is_file()
        })
        .collect();
    matches.sort();
    Ok(matches.into_iter().next())
}

/// The six world file values: x and y change per column, x and y change per
/// row, then the centre of the top-left cell.
fn parse_world_file(text: &str) -> Option<[f64; 6]> {
    let mut values = [0.0; 6];
    let mut lines = text
        .lines()
        .filter_map(|line| line.split_whitespace().next());
    for value in &mut values {
        // GDAL also accepts a decimal comma here.
        *value = finite(&lines.next()?.replace(',', "."))?;
    }
    let [a, d, b, e, x, y] = values;
    if (a == 0.0 && b == 0.0) || (d == 0.0 && e == 0.0) {
        return None;
    }
    // Two subtractions each, in GDAL's order, for the same rounding.
    Some([x - 0.5 * a - 0.5 * b, a, b, y - 0.5 * d - 0.5 * e, d, e])
}

fn parse_pam_geo_transform(text: &str) -> Option<[f64; 6]> {
    let values: Option<Vec<f64>> = text.split(',').map(|value| finite(value.trim())).collect();
    values?.try_into().ok()
}

fn finite(text: &str) -> Option<f64> {
    text.parse().ok().filter(|value: &f64| value.is_finite())
}

/// The text of `<GeoTransform>` directly below the `<PAMDataset>` root, not
/// one of a nested subdataset: `Some(None)` when there is none (or it is
/// empty/non-plain-text), and `None` when the document is malformed or
/// incomplete (unclosed/mismatched element, malformed attribute, trailing
/// content after the root, or a root other than `<PAMDataset>`), which GDAL
/// does not load.
fn pam_geo_transform(xml: &str) -> Option<Option<&str>> {
    let mut rest = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut open: Vec<&str> = Vec::new();
    let mut root_closed = false;
    let mut seen_geotransform = false;
    let mut found: Option<&str> = None;
    let mut gt_value: Option<&str> = None;
    let mut gt_invalid = false;

    loop {
        let Some(start) = rest.find('<') else {
            if !rest.trim().is_empty() {
                return None;
            }
            return if root_closed && open.is_empty() {
                Some(found)
            } else {
                None
            };
        };
        let text_before = &rest[..start];
        if open.is_empty() {
            if !text_before.trim().is_empty() {
                return None;
            }
        } else if open.len() == 2 && open[1] == "GeoTransform" && !seen_geotransform {
            let trimmed = text_before.trim();
            if !trimmed.is_empty() {
                if gt_value.is_some() {
                    gt_invalid = true;
                } else {
                    gt_value = Some(trimmed);
                }
            }
        }

        rest = &rest[start..];
        if let Some(after_cdata) = rest.strip_prefix("<![CDATA[") {
            let close = after_cdata.find("]]>")?;
            if open.is_empty() {
                return None;
            }
            if open.len() == 2 && open[1] == "GeoTransform" && !seen_geotransform {
                let payload = after_cdata[..close].trim();
                if gt_value.is_some() {
                    gt_invalid = true;
                } else {
                    gt_value = Some(payload);
                }
            }
            rest = &after_cdata[close + 3..];
            continue;
        }
        if let Some((_, close)) = [("<!--", "-->"), ("<?", "?>")]
            .into_iter()
            .find(|(prefix, _)| rest.starts_with(prefix))
        {
            let close_pos = rest.find(close)?;
            if open.len() == 2 && open[1] == "GeoTransform" && !seen_geotransform {
                gt_invalid = true;
            }
            rest = &rest[close_pos + close.len()..];
            continue;
        }
        if rest.starts_with("<!") {
            if root_closed {
                return None;
            }
            let end = find_tag_end(rest)?;
            rest = &rest[end + 1..];
            continue;
        }

        let end = find_tag_end(rest)?;
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        if let Some(name) = tag.strip_prefix('/') {
            let name = name.trim_end();
            if !is_xml_name(name) || open.pop()? != name {
                return None;
            }
            if open.len() == 1 && name == "GeoTransform" && !seen_geotransform {
                seen_geotransform = true;
                if !gt_invalid {
                    found = gt_value.filter(|v| !v.is_empty());
                }
            }
            if open.is_empty() {
                root_closed = true;
            }
        } else {
            if root_closed {
                return None;
            }
            let (name, empty) = parse_open_tag(tag)?;
            if open.is_empty() && name != "PAMDataset" {
                return None;
            }
            if open.len() == 2 && open[1] == "GeoTransform" && !seen_geotransform {
                gt_invalid = true;
            }
            if empty {
                if open.is_empty() {
                    root_closed = true;
                } else if open.len() == 1 && name == "GeoTransform" && !seen_geotransform {
                    seen_geotransform = true;
                }
                continue;
            }
            if open.len() == 1 && name == "GeoTransform" && !seen_geotransform {
                gt_value = None;
                gt_invalid = false;
            }
            open.push(name);
        }
    }
}

fn find_tag_end(rest: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, byte) in rest.bytes().enumerate().skip(1) {
        match quote {
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'<' => return None,
            None if byte == b'>' => return Some(i),
            None => {}
        }
    }
    None
}

fn is_xml_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
}

fn is_xml_name_char(b: u8) -> bool {
    is_xml_name_start(b) || b.is_ascii_digit() || b == b'-' || b == b'.'
}

fn is_xml_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && is_xml_name_start(bytes[0])
        && bytes[1..].iter().all(|&b| is_xml_name_char(b))
}

/// Parse an XML start or empty-element tag interior (between `<` and `>`),
/// verifying strict `name="value"` / `name='value'` attributes.
fn parse_open_tag(tag: &str) -> Option<(&str, bool)> {
    let (body, empty) = match tag.strip_suffix('/') {
        Some(stripped) => (stripped, true),
        None => (tag, false),
    };
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() && is_xml_name_char(bytes[i]) {
        i += 1;
    }
    let name = &body[..i];
    if !is_xml_name(name) {
        return None;
    }
    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == bytes.len() {
            break;
        }
        if i == ws_start {
            return None;
        }
        let attr_start = i;
        while i < bytes.len() && is_xml_name_char(bytes[i]) {
            i += 1;
        }
        if !is_xml_name(&body[attr_start..i]) {
            return None;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return None;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            return None;
        }
        let quote = bytes[i];
        i += 1;
        while i < bytes.len() && bytes[i] != quote {
            if bytes[i] == b'<' {
                return None;
            }
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        i += 1;
    }
    Some((name, empty))
}

/// Whether a `.tab` file registers an image, with lines such as
/// `(500000,1800000) (0,0) Label "Pt 1",`. A vector table does not.
fn has_tab_control_points(text: &str) -> bool {
    text.lines().any(|line| {
        line.trim_start().starts_with('(') && line.to_ascii_lowercase().contains("label")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_file_values_give_the_corner_of_the_top_left_cell() {
        let north_up = "10.0\n0.0\r\n0.0\n\n-10.0\n500005.0\n1799995.0\n";
        assert_eq!(
            parse_world_file(north_up),
            Some([500_000.0, 10.0, 0.0, 1_800_000.0, 0.0, -10.0])
        );
        assert_eq!(
            parse_world_file("8\n-6\n-6\n-8\n101\n193\n"),
            Some([100.0, 8.0, -6.0, 200.0, -6.0, -8.0])
        );
        assert_eq!(
            parse_world_file("0,5\n0\n0\n-0,5\n10\n20"),
            Some([9.75, 0.5, 0.0, 20.25, 0.0, -0.5])
        );
        for bad in [
            "",
            "10\n0\n0\n-10\n500005\n",
            "0\n0\n0\n0\n1\n1\n",
            "10\n0\n0\n-10\nx\n1\n",
            "10\n0\n0\nnan\n1\n1\n",
        ] {
            assert_eq!(parse_world_file(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn world_file_names_follow_gdal() {
        assert_eq!(
            world_file_extensions(Path::new("a/dem.TIF")),
            ["tfw", "tifw", "wld"]
        );
        assert_eq!(
            world_file_extensions(Path::new("dem.tiff")),
            ["tfw", "tiffw", "wld"]
        );
        assert_eq!(world_file_extensions(Path::new("dem")), ["wld"]);
    }

    #[test]
    fn pam_geotransform_is_the_datasets_own() {
        let xml = "<?xml version=\"1.0\"?><PAMDataset>\n<!-- <GeoTransform>0</GeoTransform> -->\
                   <SRS dataAxisToSRSAxisMapping=\"1,2\">PROJCS[]</SRS><Empty/>\
                   <GeoTransform>  5.0e+05, 1.0e+01, 0, 1.8e+06, 0, -1.0e+01</GeoTransform></PAMDataset>";
        assert_eq!(
            pam_geo_transform(xml)
                .flatten()
                .and_then(parse_pam_geo_transform),
            Some([500_000.0, 10.0, 0.0, 1_800_000.0, 0.0, -10.0])
        );
        let nested = "<PAMDataset><Subdataset name=\"2\"><PAMDataset><GeoTransform>0,1,0,0,0,1\
                      </GeoTransform></PAMDataset></Subdataset></PAMDataset>";
        assert_eq!(pam_geo_transform(nested), Some(None));
        assert_eq!(pam_geo_transform("<PAMDataset/>"), Some(None));
        assert_eq!(parse_pam_geo_transform("0,1,0,0,0"), None);
    }

    #[test]
    fn incomplete_pam_is_not_loaded() {
        for bad in [
            "<PAMDataset><GeoTransform>0,1,0,0,0,-1",
            "<PAMDataset><GeoTransform>0,1,0,0,0,-1</GeoTransform>",
            "<PAMDataset><GeoTransform>0,1,0,0,0,-1</SRS></PAMDataset>",
            "<Other><GeoTransform>0,1,0,0,0,-1</GeoTransform></Other>",
        ] {
            assert_eq!(pam_geo_transform(bad).flatten(), None, "{bad:?}");
        }
        assert_eq!(
            pam_geo_transform(
                "<PAMDataset><GeoTransform>0,1,0,0,0,-1</GeoTransform ></PAMDataset>"
            ),
            Some(Some("0,1,0,0,0,-1"))
        );
    }

    #[test]
    fn pam_handles_quoted_gt_in_attributes_and_cdata_geotransform() {
        let quoted = "<PAMDataset><Metadata><MDI key=\"a>b\" alt='c>d'/></Metadata>\
                      <GeoTransform>0,1,0,0,0,-1</GeoTransform></PAMDataset>";
        assert_eq!(pam_geo_transform(quoted), Some(Some("0,1,0,0,0,-1")));

        let unclosed_quote = "<PAMDataset><Metadata><MDI key=\"a>b/></Metadata>\
                              <GeoTransform>0,1,0,0,0,-1</GeoTransform></PAMDataset>";
        assert_eq!(pam_geo_transform(unclosed_quote), None);

        let cdata =
            "<PAMDataset><GeoTransform><![CDATA[0,1,0,0,0,-1]]></GeoTransform></PAMDataset>";
        assert_eq!(pam_geo_transform(cdata), Some(Some("0,1,0,0,0,-1")));

        let cdata_indented = "<PAMDataset><GeoTransform>\n  <![CDATA[100,10,0,200,0,-10]]>\n</GeoTransform></PAMDataset>";
        assert_eq!(
            pam_geo_transform(cdata_indented),
            Some(Some("100,10,0,200,0,-10"))
        );

        // Comments before or after CDATA inside <GeoTransform> prevent using PAM transform (GDAL parity).
        let comment_before = "<PAMDataset><GeoTransform><!-- x --><![CDATA[100,10,0,200,0,-10]]></GeoTransform></PAMDataset>";
        let comment_after = "<PAMDataset><GeoTransform><![CDATA[100,10,0,200,0,-10]]><!-- x --></GeoTransform></PAMDataset>";
        assert_eq!(pam_geo_transform(comment_before), Some(None));
        assert_eq!(pam_geo_transform(comment_after), Some(None));

        let unclosed_cdata =
            "<PAMDataset><GeoTransform><![CDATA[0,1,0,0,0,-1</GeoTransform></PAMDataset>";
        assert_eq!(pam_geo_transform(unclosed_cdata), None);

        // Malformed trailing content and bare attributes reject the PAM document.
        assert_eq!(
            pam_geo_transform(
                "<PAMDataset><GeoTransform>0,1,0,0,0,-1</GeoTransform></PAMDataset><Extra"
            ),
            None
        );
        assert_eq!(
            pam_geo_transform(
                "<PAMDataset><GeoTransform bogus>0,1,0,0,0,-1</GeoTransform></PAMDataset>"
            ),
            None
        );

        // Empty <GeoTransform></GeoTransform> matches <GeoTransform/> (absent, not invalid).
        assert_eq!(
            pam_geo_transform("<PAMDataset><GeoTransform></GeoTransform></PAMDataset>"),
            Some(None)
        );
        assert_eq!(
            pam_geo_transform("<PAMDataset><GeoTransform>   </GeoTransform></PAMDataset>"),
            Some(None)
        );
        assert_eq!(
            pam_geo_transform("<PAMDataset><GeoTransform/></PAMDataset>"),
            Some(None)
        );

        // UTF-8 BOM before <PAMDataset> is accepted (GDAL parity).
        let bom_xml =
            "\u{feff}<PAMDataset><GeoTransform>100,10,0,200,0,-10</GeoTransform></PAMDataset>";
        assert_eq!(pam_geo_transform(bom_xml), Some(Some("100,10,0,200,0,-10")));

        // Blank/whitespace-only CDATA before valid text creates two child nodes -> absent (GDAL parity).
        assert_eq!(
            pam_geo_transform(
                "<PAMDataset><GeoTransform><![CDATA[]]>100,10,0,200,0,-10</GeoTransform></PAMDataset>"
            ),
            Some(None)
        );
        assert_eq!(
            pam_geo_transform(
                "<PAMDataset><GeoTransform><![CDATA[   ]]>100,10,0,200,0,-10</GeoTransform></PAMDataset>"
            ),
            Some(None)
        );
        assert_eq!(
            pam_geo_transform("<PAMDataset><GeoTransform><![CDATA[]]></GeoTransform></PAMDataset>"),
            Some(None)
        );
    }
}
