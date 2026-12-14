//! Match speed on a synthetic index of 2 million names.
//!
//! Run: `cargo bench --bench match_speed`

use std::fmt::Write as _;
use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion};
use lsplus::filter::{ignore_case_for, Filter, Matcher, PatternKind};
use lsplus::index::{attr, Index};

const ENTRIES: u64 = 2_000_000;
const WORDS: [&str; 8] = ["report", "Invoice", "photo", "main", "README", "config", "backup", "data"];
const EXTS: [&str; 8] = ["txt", "pdf", "jpg", "rs", "md", "toml", "zip", "json"];

fn synthetic_index() -> Index {
    let mut index = Index::with_capacity(r"C:\", ENTRIES as usize);
    let root = (5u64 << 48) | 5;
    let mut name = String::new();
    for i in 0..ENTRIES {
        name.clear();
        let w = WORDS[(i % 8) as usize];
        let e = EXTS[((i / 8) % 8) as usize];
        let _ = write!(name, "{w}_{i:07}.{e}");
        // One directory for each 1000 entries keeps the tree realistic.
        let parent = if i % 1000 == 0 { root } else { (1u64 << 48) | (100 + (i / 1000) * 1000) };
        let attrs = if i % 1000 == 0 { attr::DIRECTORY } else { attr::ARCHIVE };
        index.push((1u64 << 48) | (100 + i), parent, attrs, &name).unwrap();
    }
    index.link();
    index
}

fn count_matches(index: &Index, filter: &Filter) -> usize {
    (0..index.len() as u32)
        .filter(|&i| {
            let name = index.name(i);
            index.is_live(i) && filter.match_attrs(index.attrs(i)) && filter.match_ext(name) && filter.match_name(name)
        })
        .count()
}

fn bench(c: &mut Criterion) {
    let index = synthetic_index();
    let mut group = c.benchmark_group("match_2m_names");
    group.sample_size(20);
    let cases: [(&str, &str, PatternKind); 5] = [
        ("substring_case_sensitive", "Invoice_00", PatternKind::Substring),
        ("substring_smart_case", "readme", PatternKind::Substring),
        ("glob", "*_12*.rs", PatternKind::Glob),
        ("regex", r"^(main|config)_\d+5\.toml$", PatternKind::Regex),
        ("match_all", "", PatternKind::Substring),
    ];
    for (label, pattern, kind) in cases {
        let matcher = Matcher::new(Some(pattern), kind, ignore_case_for(Some(pattern), false)).unwrap();
        let filter = Filter { matcher, include_hidden: true, max_depth: u32::MAX, ..Filter::default() };
        assert!(count_matches(&index, &filter) > 0, "{label} must match something");
        group.bench_function(label, |b| b.iter(|| black_box(count_matches(black_box(&index), &filter))));
    }
    let ext_filter = Filter { exts: vec!["rs".into(), "toml".into()], include_hidden: true, ..Filter::default() };
    group.bench_function("extension_filter", |b| b.iter(|| black_box(count_matches(&index, &ext_filter))));
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
