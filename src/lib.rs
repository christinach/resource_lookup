use anyhow::{anyhow, Context, Result};
use marctk::Record;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub fn run() -> anyhow::Result<()> {
    #[derive(Debug, Clone)]
    struct Links {
        electronic_ids_from_776: HashSet<String>,
        urls_from_856: HashSet<String>,
    }

    fn norm(s: &str) -> String {
        s.replace('ǂ', "").trim().to_string()
    }

    fn get_record_001(record: &Record) -> Option<String> {
        record
            .control_fields()
            .iter()
            .find(|cf| cf.tag() == "001")
            .map(|cf| norm(cf.content()))
    }

    fn extract_urls_from_856(record: &Record) -> HashSet<String> {
        let mut out = HashSet::new();

        for field in record.fields() {
            if field.tag() != "856" {
                continue;
            }

            let ind2 = field.ind2();
            if ind2 != "1" && ind2 != "4" {
                continue;
            }

            for subfield in field.subfields() {
                if subfield.code() != "u" {
                    continue;
                }

                let u = norm(subfield.content());
                if !u.is_empty() {
                    out.insert(u);
                }
            }
        }

        out
    }

    fn normalize_marcxml_code_and_indicators(xml: &str) -> String {
        fn normalize_attr(xml: &str, attr_prefix: &str, fallback: &str) -> String {
            let mut out = String::with_capacity(xml.len());
            let mut cursor = 0;

            while let Some(rel_start) = xml[cursor..].find(attr_prefix) {
                let start = cursor + rel_start;
                let value_start = start + attr_prefix.len();

                let Some(rel_end) = xml[value_start..].find('"') else {
                    out.push_str(&xml[cursor..]);
                    return out;
                };
                let value_end = value_start + rel_end;

                let raw = &xml[value_start..value_end];
                let cleaned = raw.replace('ǂ', "");
                let normalized = if cleaned.len() == 1 && cleaned.is_ascii() {
                    cleaned
                } else {
                    fallback.to_string()
                };

                out.push_str(&xml[cursor..value_start]);
                out.push_str(&normalized);
                cursor = value_end;
            }

            out.push_str(&xml[cursor..]);
            out
        }

        let s1 = normalize_attr(xml, "code=\"", " ");
        let s2 = normalize_attr(&s1, "ind1=\"", " ");
        normalize_attr(&s2, "ind2=\"", " ")
    }

    fn process_one_xml(path: &Path) -> Result<Vec<Record>> {
        let raw_xml =
            fs::read_to_string(path).with_context(|| format!("read XML text {:?}", path))?;
        let normalized_xml = normalize_marcxml_code_and_indicators(&raw_xml);
        let iter = Record::from_xml(&normalized_xml);

        let mut records = Vec::new();
        for (idx, rec) in iter.enumerate() {
            let record =
                rec.map_err(|e| anyhow!("parse record {} in {:?}: {}", idx + 1, path, e))?;
            records.push(record);
        }

        Ok(records)
    }

    fn untar_gz_and_collect_xmls(
        tar_gz_path: &Path,
        extract_dir: &Path,
        archive_idx: usize,
    ) -> Result<Vec<PathBuf>> {
        use flate2::read::GzDecoder;
        use tar::Archive;

        fs::create_dir_all(extract_dir)?;

        let f = File::open(tar_gz_path).with_context(|| format!("open {:?}", tar_gz_path))?;
        let gz = GzDecoder::new(f);
        let mut archive = Archive::new(gz);

        archive
            .unpack(extract_dir)
            .with_context(|| format!("unpack {:?} into {:?}", tar_gz_path, extract_dir))?;

        let mut xmls = Vec::new();
        let mut seq = 0usize;

        for entry in walkdir::WalkDir::new(extract_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }

            let p = entry.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };

            let is_xml = name.ends_with(".xml") || name.contains(".xml_new_");
            if !is_xml {
                continue;
            }

            let new_name = if seq == 0 {
                format!("fulldump_{}.xml", archive_idx)
            } else {
                format!("fulldump_{}_{}.xml", archive_idx, seq)
            };

            let new_path = extract_dir.join(new_name);
            if p != new_path {
                fs::rename(p, &new_path)
                    .with_context(|| format!("rename {:?} -> {:?}", p, new_path))?;
            }

            xmls.push(new_path);
            seq += 1;
        }

        xmls.sort();
        xmls.dedup();
        Ok(xmls)
    }

    fn normalize_oclc(raw: &str) -> Option<String> {
        let s = norm(raw).to_lowercase();

        if !s.contains("oclc") && !s.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }

        let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            None
        } else {
            Some(digits)
        }
    }

    fn extract_776_oclcs(record: &Record) -> HashSet<String> {
        let mut out = HashSet::new();

        for field in record.fields() {
            if field.tag() != "776" {
                continue;
            }

            for sf in field.subfields() {
                if sf.code() == "w" {
                    if let Some(oclc) = normalize_oclc(sf.content()) {
                        out.insert(oclc);
                    }
                }
            }
        }

        out
    }

    fn extract_035_oclcs(record: &Record) -> HashSet<String> {
        let mut out = HashSet::new();

        for field in record.fields() {
            if field.tag() != "035" {
                continue;
            }

            for sf in field.subfields() {
                if sf.code() == "a" || sf.code() == "z" {
                    if let Some(oclc) = normalize_oclc(sf.content()) {
                        out.insert(oclc);
                    }
                }
            }
        }

        out
    }

    fn write_tsv(out_path: PathBuf, map: &HashMap<String, Links>) -> Result<()> {
        let file = File::create(out_path)?;
        let mut w = BufWriter::new(file);

        writeln!(w, "SOURCE_001\tElectronic_IDs_from_776\tURLs_from_856")?;

        let mut keys: Vec<_> = map.keys().collect();
        keys.sort();

        for id001 in keys {
            let links = &map[id001];

            let mut ids: Vec<_> = links.electronic_ids_from_776.iter().cloned().collect();
            ids.sort();
            let mut urls: Vec<_> = links.urls_from_856.iter().cloned().collect();
            urls.sort();

            if ids.is_empty() && urls.is_empty() {
                continue;
            }

            writeln!(w, "{}\t{}\t{}", id001, ids.join(" | "), urls.join(" | "))?;
        }

        Ok(())
    }

    fn main() -> Result<()> {
        let input_dir = std::env::var("DATA_INPUT_DIR").unwrap_or_else(|_| ".".to_string());
        let output_dir = std::env::var("DATA_OUTPUT_DIR").unwrap_or_else(|_| ".".to_string());

        let input_dir = PathBuf::from(input_dir);
        let out_dir = PathBuf::from(output_dir);

        let mut archives = Vec::new();
        for entry in fs::read_dir(&input_dir).with_context(|| format!("read_dir {:?}", input_dir))?
        {
            let entry = entry?;
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name.ends_with(".tar.gz") {
                        archives.push(p);
                    }
                }
            }
        }

        if archives.is_empty() {
            return Err(anyhow!("No .tar.gz files found in {:?}", input_dir));
        }

        let mut all_xmls: Vec<PathBuf> = Vec::new();
        let extract_base = out_dir.join("marcxml_extract_tmp");

        for (i, tar_gz) in archives.iter().enumerate() {
            let extract_dir = extract_base.join(format!("archive_{}", i));
            let xmls = untar_gz_and_collect_xmls(tar_gz, &extract_dir, i)?;
            all_xmls.extend(xmls);
        }

        all_xmls.sort();
        all_xmls.dedup();

        if all_xmls.is_empty() {
            return Err(anyhow!(
                "No XML files found after extracting {:?}",
                archives
            ));
        }

        let record_batches: Vec<Vec<Record>> = all_xmls
            .par_iter()
            .map(|xml_path| process_one_xml(xml_path))
            .collect::<Result<Vec<_>>>()?;

        let all_records: Vec<Record> = record_batches.into_iter().flatten().collect();

        let mut target_urls_by_oclc: HashMap<String, HashSet<String>> = HashMap::new();
        let mut source_776_by_001: HashMap<String, HashSet<String>> = HashMap::new();

        for record in &all_records {
            let id001 = match get_record_001(record) {
                Some(v) => v,
                None => continue,
            };

            let oclc_776 = extract_776_oclcs(record);
            if !oclc_776.is_empty() {
                source_776_by_001
                    .entry(id001.clone())
                    .or_default()
                    .extend(oclc_776);
            }

            let oclc_035 = extract_035_oclcs(record);
            let urls_856 = extract_urls_from_856(record);

            if !oclc_035.is_empty() && !urls_856.is_empty() {
                for oclc in oclc_035 {
                    target_urls_by_oclc
                        .entry(oclc)
                        .or_default()
                        .extend(urls_856.iter().cloned());
                }
            }
        }

        let mut merged: HashMap<String, Links> = HashMap::new();

        for (src001, oclcs) in source_776_by_001 {
            let entry = merged.entry(src001).or_insert_with(|| Links {
                electronic_ids_from_776: HashSet::new(),
                urls_from_856: HashSet::new(),
            });

            for oclc in oclcs {
                entry
                    .electronic_ids_from_776
                    .insert(format!("(OCoLC){oclc}"));

                if let Some(urls) = target_urls_by_oclc.get(&oclc) {
                    entry.urls_from_856.extend(urls.iter().cloned());
                }
            }
        }

        merged.retain(|_, links| {
            !links.electronic_ids_from_776.is_empty() && !links.urls_from_856.is_empty()
        });

        let out_path = out_dir.join("links_from_776_to_urls_from_856.tsv");
        write_tsv(out_path, &merged)?;

        Ok(())
    }

    main()
}
