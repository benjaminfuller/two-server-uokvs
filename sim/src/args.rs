//! Minimal key=value argument parsing.
use std::collections::HashMap;

pub struct Args(HashMap<String, String>);

impl Args {
    pub fn parse(v: &[String]) -> Self {
        let mut m = HashMap::new();
        for s in v {
            let (k, val) = s
                .split_once('=')
                .unwrap_or_else(|| panic!("argument `{s}` is not key=value"));
            m.insert(k.to_string(), val.to_string());
        }
        Args(m)
    }
    fn get<T: std::str::FromStr>(&self, k: &str, d: T) -> T {
        match self.0.get(k) {
            Some(v) => v.parse().unwrap_or_else(|_| panic!("bad value for {k}: {v}")),
            None => d,
        }
    }
    pub fn usize(&self, k: &str, d: usize) -> usize {
        self.get(k, d)
    }
    pub fn u64(&self, k: &str, d: u64) -> u64 {
        self.get(k, d)
    }
    pub fn f64(&self, k: &str, d: f64) -> f64 {
        self.get(k, d)
    }
    pub fn bool(&self, k: &str, d: bool) -> bool {
        match self.0.get(k).map(|s| s.as_str()) {
            Some("1") | Some("true") => true,
            Some("0") | Some("false") => false,
            Some(v) => panic!("bad bool for {k}: {v}"),
            None => d,
        }
    }
    pub fn floats(&self, k: &str, d: &[f64]) -> Vec<f64> {
        match self.0.get(k) {
            Some(v) => v.split(',').map(|x| x.parse().expect("bad float")).collect(),
            None => d.to_vec(),
        }
    }
    pub fn usizes(&self, k: &str, d: &[usize]) -> Vec<usize> {
        match self.0.get(k) {
            Some(v) => v.split(',').map(|x| x.parse().expect("bad integer")).collect(),
            None => d.to_vec(),
        }
    }
}
