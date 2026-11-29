use regex::Regex;

pub fn compile_named_regexes<T, F>(
    defs: &[(&str, &str)],
    mut build: F,
) -> Result<Vec<T>, regex::Error>
where
    F: FnMut(String, Regex) -> T,
{
    defs.iter()
        .map(|(name, pattern)| Regex::new(pattern).map(|regex| build((*name).to_string(), regex)))
        .collect()
}
