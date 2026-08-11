use anyhow::{Context, Result, anyhow};
use marctk::Record;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub fn run() -> anyhow::Result<()> {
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

    fn normalize_isbn(raw: &str) -> Option<String> {
        let s = norm(raw).to_uppercase();
        let compact: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).collect();

        if compact.len() == 13 && compact.chars().all(|c| c.is_ascii_digit()) {
            return Some(compact);
        }

        if compact.len() == 10 {
            let mut chars = compact.chars();
            let last = chars.next_back()?;
            let first_nine_are_digits = chars.all(|c| c.is_ascii_digit());
            if first_nine_are_digits && (last.is_ascii_digit() || last == 'X') {
                return Some(compact);
            }
        }

        None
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

    fn extract_776_isbns(record: &Record) -> HashSet<String> {
        let mut out = HashSet::new();

        for field in record.fields() {
            if field.tag() != "776" {
                continue;
            }

            for sf in field.subfields() {
                if sf.code() == "z" {
                    if let Some(isbn) = normalize_isbn(sf.content()) {
                        out.insert(isbn);
                    }
                }
            }
        }

        out
    }

    fn extract_020_isbns(record: &Record) -> HashSet<String> {
        let mut out = HashSet::new();

        for field in record.fields() {
            if field.tag() != "020" {
                continue;
            }

            for sf in field.subfields() {
                if sf.code() == "a" {
                    if let Some(isbn) = normalize_isbn(sf.content()) {
                        out.insert(isbn);
                    }
                }
            }
        }

        out
    }

    fn build_matches_from_776_to_035(
        source_776_by_001: &HashMap<String, HashSet<String>>,
        target_ids_by_oclc: &HashMap<String, HashSet<String>>,
    ) -> HashMap<String, HashSet<String>> {
        let mut merged = HashMap::new();

        for (src001, oclcs) in source_776_by_001 {
            let entry: &mut HashSet<String> = merged.entry(src001.clone()).or_default();

            for oclc in oclcs {
                if let Some(ids) = target_ids_by_oclc.get(oclc) {
                    entry.extend(ids.iter().cloned());
                }
            }
        }

        merged
    }

    fn build_isbn_matches_from_776z_to_020(
        source_776z_by_001: &HashMap<String, HashSet<String>>,
        target_ids_by_isbn: &HashMap<String, HashSet<String>>,
    ) -> (
        HashMap<String, HashSet<String>>,
        HashMap<String, HashSet<String>>,
    ) {
        let mut matched_isbns_by_001: HashMap<String, HashSet<String>> = HashMap::new();
        let mut matched_target_ids_by_001: HashMap<String, HashSet<String>> = HashMap::new();

        for (src001, isbns) in source_776z_by_001 {
            let mut matched_isbns: HashSet<String> = HashSet::new();
            let mut matched_target_ids: HashSet<String> = HashSet::new();

            for isbn in isbns {
                if let Some(ids) = target_ids_by_isbn.get(isbn) {
                    let non_self_ids: Vec<String> = ids
                        .iter()
                        .filter(|id| *id != src001)
                        .cloned()
                        .collect();

                    if !non_self_ids.is_empty() {
                        matched_isbns.insert(isbn.clone());
                        matched_target_ids.extend(non_self_ids);
                    }
                }
            }

            if !matched_target_ids.is_empty() {
                matched_isbns_by_001.insert(src001.clone(), matched_isbns);
                matched_target_ids_by_001.insert(src001.clone(), matched_target_ids);
            }
        }

        (matched_isbns_by_001, matched_target_ids_by_001)
    }

    fn write_tsv(
        out_path: PathBuf,
        matched_isbns_by_001: &HashMap<String, HashSet<String>>,
        isbn_matches_by_001: &HashMap<String, HashSet<String>>,
    ) -> Result<usize> {
        let file = File::create(out_path)?;
        let mut w = BufWriter::new(file);

        writeln!(w, "SOURCE_001\tMatched_776z_ISBNs\tMatched_020_001s")?;

        let mut keys: Vec<_> = isbn_matches_by_001.keys().cloned().collect();
        keys.sort();

        let mut rows_written = 0usize;
        for id001 in keys {
            let mut matched_isbns: Vec<String> = matched_isbns_by_001
                .get(&id001)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            matched_isbns.sort();

            let mut matched_isbn_ids: Vec<String> = isbn_matches_by_001
                .get(&id001)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            matched_isbn_ids.sort();

            writeln!(
                w,
                "{}\t{}\t{}",
                id001,
                matched_isbns.join(" | "),
                matched_isbn_ids.join(" | ")
            )?;
            rows_written += 1;
        }

        Ok(rows_written)
    }

    fn write_matching_records_xml(
        out_path: PathBuf,
        all_records: &[Record],
        isbn_matches_by_001: &HashMap<String, HashSet<String>>,
    ) -> Result<usize> {
        let mut matched_ids: HashSet<String> = HashSet::new();
        for (src_id, target_ids) in isbn_matches_by_001 {
            matched_ids.insert(src_id.clone());
            matched_ids.extend(target_ids.iter().cloned());
        }

        let file = File::create(out_path)?;
        let mut w = BufWriter::new(file);

        writeln!(w, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
        writeln!(
            w,
            "<collection xmlns=\"http://www.loc.gov/MARC21/slim\">"
        )?;

        let mut written = 0usize;
        for record in all_records {
            let Some(id001) = get_record_001(record) else {
                continue;
            };

            if !matched_ids.contains(&id001) {
                continue;
            }

            let record_xml = record.to_xml_string();
            writeln!(w, "{}", record_xml)?;
            written += 1;
        }

        writeln!(w, "</collection>")?;
        Ok(written)
    }

    fn main() -> Result<()> {
        let input_dir = std::env::var("DATA_INPUT_DIR").unwrap_or_else(|_| ".".to_string());
        let output_dir = std::env::var("DATA_OUTPUT_DIR").unwrap_or_else(|_| ".".to_string());

        let input_dir = PathBuf::from(input_dir);
        let out_dir = PathBuf::from(output_dir);

        let mut archives = Vec::new();
        for entry in
            fs::read_dir(&input_dir).with_context(|| format!("read_dir {:?}", input_dir))?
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
        eprintln!(
            "Found {} .tar.gz archive(s) in {:?}",
            archives.len(),
            input_dir
        );

        let mut all_xmls: Vec<PathBuf> = Vec::new();
        let extract_base = out_dir.join("marcxml_extract_tmp");

        for (i, tar_gz) in archives.iter().enumerate() {
            let extract_dir = extract_base.join(format!("archive_{}", i));
            let xmls = untar_gz_and_collect_xmls(tar_gz, &extract_dir, i)?;
            all_xmls.extend(xmls);
        }

        all_xmls.sort();
        all_xmls.dedup();
        eprintln!("Extracted {} XML file(s)", all_xmls.len());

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
        eprintln!("Parsed {} MARC record(s)", all_records.len());

        let mut target_ids_by_oclc: HashMap<String, HashSet<String>> = HashMap::new();
        let mut target_ids_by_isbn: HashMap<String, HashSet<String>> = HashMap::new();
        let mut source_776_by_001: HashMap<String, HashSet<String>> = HashMap::new();
        let mut source_776z_by_001: HashMap<String, HashSet<String>> = HashMap::new();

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
            if !oclc_035.is_empty() {
                for oclc in oclc_035 {
                    target_ids_by_oclc
                        .entry(oclc)
                        .or_default()
                        .insert(id001.clone());
                }
            }

            let isbn_776z = extract_776_isbns(record);
            if !isbn_776z.is_empty() {
                source_776z_by_001
                    .entry(id001.clone())
                    .or_default()
                    .extend(isbn_776z);
            }

            let isbn_020 = extract_020_isbns(record);
            if !isbn_020.is_empty() {
                for isbn in isbn_020 {
                    target_ids_by_isbn
                        .entry(isbn)
                        .or_default()
                        .insert(id001.clone());
                }
            }
        }

        eprintln!(
            "Collected {} source 776$w record(s), {} source 776$z record(s), {} unique 035 OCLC key(s), and {} unique 020 ISBN key(s)",
            source_776_by_001.len(),
            source_776z_by_001.len(),
            target_ids_by_oclc.len(),
            target_ids_by_isbn.len()
        );

        let _merged = build_matches_from_776_to_035(&source_776_by_001, &target_ids_by_oclc);
        let (matched_isbns_by_001, isbn_merged) =
            build_isbn_matches_from_776z_to_020(&source_776z_by_001, &target_ids_by_isbn);
        let out_path = out_dir.join("links_from_776_to_035_matches.tsv");
        let rows_written = write_tsv(out_path.clone(), &matched_isbns_by_001, &isbn_merged)?;
        eprintln!(
            "Wrote {} row(s) to {:?} (excluding header)",
            rows_written, out_path
        );

        let xml_out_path = out_dir.join("isbn_matching_records.xml");
        let xml_records_written =
            write_matching_records_xml(xml_out_path.clone(), &all_records, &isbn_merged)?;
        eprintln!(
            "Wrote {} MARCXML matched record(s) to {:?}",
            xml_records_written, xml_out_path
        );

        Ok(())
    }

    main()
}
