//! Small statistics helpers.

/// Pearson chi-square statistic of `obs` against a uniform expectation.
pub fn chi2_uniform(obs: &[u64]) -> (f64, usize) {
    let n: u64 = obs.iter().sum();
    let k = obs.len();
    let e = n as f64 / k as f64;
    let chi = obs.iter().map(|&o| (o as f64 - e).powi(2) / e).sum();
    (chi, k - 1)
}

/// Upper-tail p-value of a chi-square statistic, via the Wilson-Hilferty
/// normal approximation (accurate for df >= 30).
pub fn chi2_pvalue(chi: f64, df: usize) -> f64 {
    let k = df as f64;
    let z = ((chi / k).powf(1.0 / 3.0) - (1.0 - 2.0 / (9.0 * k))) / (2.0 / (9.0 * k)).sqrt();
    0.5 * erfc(z / std::f64::consts::SQRT_2)
}

/// Complementary error function (Numerical Recipes, fractional error < 1.2e-7).
pub fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let r = t
        * (-z * z - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806
                            + t * (0.27886807
                                + t * (-1.13520398
                                    + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    if x >= 0.0 { r } else { 2.0 - r }
}

/// Two-proportion z statistic for hits1/n1 vs hits2/n2.
pub fn two_prop_z(h1: u64, n1: u64, h2: u64, n2: u64) -> f64 {
    let p1 = h1 as f64 / n1 as f64;
    let p2 = h2 as f64 / n2 as f64;
    let p = (h1 + h2) as f64 / (n1 + n2) as f64;
    let se = (p * (1.0 - p) * (1.0 / n1 as f64 + 1.0 / n2 as f64)).sqrt();
    if se == 0.0 { 0.0 } else { (p1 - p2) / se }
}
