//! Spare parts that stand in for lost ones.
//!
//! Asking for a lost part again costs a whole trip to the PC and back, which
//! on a poor Wi-Fi link is several pictures long. So every picture brings a
//! few spare parts along. Any of them can replace any lost part, and only
//! when more is lost than there are spares does the PC have to be asked.
//!
//! This is a Reed-Solomon code. Each spare part is a different weighted sum
//! of all the picture's parts, counted byte by byte in a field of 256 numbers
//! where every sum and product is a byte again. With the weights of a Cauchy
//! matrix, as many sums as there are missing parts always suffice to solve
//! for them.

/// Real and spare parts together: the field has no more numbers to tell them apart.
const MOST_PARTS: usize = 256;

/// The powers of 2 in the field (twice over, so that adding two logarithms
/// needs no wrapping) and the logarithm of every number but 0.
const TABLES: ([u8; 512], [u8; 256]) = {
    let (mut power, mut log) = ([0u8; 512], [0u8; 256]);
    let (mut value, mut exponent) = (1u16, 0);
    while exponent < 255 {
        power[exponent] = value as u8;
        power[exponent + 255] = value as u8;
        log[value as usize] = exponent as u8;
        value <<= 1;
        if value > 255 {
            value ^= 0x11d;
        }
        exponent += 1;
    }
    (power, log)
};
static POWER: [u8; 512] = TABLES.0;
static LOG: [u8; 256] = TABLES.1;

fn product(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    POWER[usize::from(LOG[usize::from(a)]) + usize::from(LOG[usize::from(b)])]
}

/// `a` must not be 0.
fn inverse(a: u8) -> u8 {
    POWER[255 - usize::from(LOG[usize::from(a)])]
}

/// Adds `weight` times `part` to `sum`. A part shorter than the sum counts as
/// if it ended in zeroes.
fn add_weighted(sum: &mut [u8], part: &[u8], weight: u8) {
    if weight == 0 {
        return;
    }
    let mut times_weight = [0u8; 256];
    for (value, result) in times_weight.iter_mut().enumerate() {
        *result = product(value as u8, weight);
    }
    for (sum, &byte) in sum.iter_mut().zip(part) {
        *sum ^= times_weight[usize::from(byte)];
    }
}

/// How much real part `part` weighs in spare part `spare`. Spares are
/// numbered from the top so that the two never meet.
fn weight(spare: usize, part: usize) -> u8 {
    inverse((MOST_PARTS - 1 - spare) as u8 ^ part as u8)
}

/// How many spares a picture of this many parts gets: about a fifth more,
/// which outlasts losing every tenth part. Pictures too large for the code
/// get none and rely on asking.
pub fn spares_for(parts: usize) -> usize {
    (1 + parts / 5).min(MOST_PARTS.saturating_sub(parts))
}

/// Makes the spare parts for a picture. All parts but the last are equally long.
pub fn spares<'a>(parts: impl ExactSizeIterator<Item = &'a [u8]> + Clone) -> Vec<Vec<u8>> {
    let length = parts.clone().next().map_or(0, <[u8]>::len);
    (0..spares_for(parts.len()))
        .map(|spare| {
            let mut sum = vec![0; length];
            for (index, part) in parts.clone().enumerate() {
                add_weighted(&mut sum, part, weight(spare, index));
            }
            sum
        })
        .collect()
}

/// Fills in the missing real parts, the first `count` of `parts`, from the
/// spares behind them. A restored last part may have zeroes at its end that
/// were not there. False when too much is missing.
pub fn restore(parts: &mut [Option<Vec<u8>>], count: usize) -> bool {
    let (real, spare) = parts.split_at_mut(count);
    let missing: Vec<usize> = (0..count).filter(|&index| real[index].is_none()).collect();
    let mut sums: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(missing.len());
    for (number, sum) in spare.iter_mut().enumerate() {
        if sums.len() == missing.len() {
            break;
        }
        let Some(mut sum) = sum.take() else { continue };
        // Taking away what is here leaves a sum of the missing parts alone.
        for (index, part) in real.iter().enumerate() {
            if let Some(part) = part {
                add_weighted(&mut sum, part, weight(number, index));
            }
        }
        sums.push((missing.iter().map(|&index| weight(number, index)).collect(), sum));
    }
    if sums.len() < missing.len() {
        return false;
    }
    // Solve for the missing parts by elimination.
    for column in 0..missing.len() {
        let Some(row) = (column..sums.len()).find(|&row| sums[row].0[column] != 0) else { return false };
        sums.swap(column, row);
        let (mut weights, mut sum) = std::mem::take(&mut sums[column]);
        let scale = inverse(weights[column]);
        for byte in weights.iter_mut().chain(&mut sum) {
            *byte = product(*byte, scale);
        }
        for (_, (other_weights, other_sum)) in sums.iter_mut().enumerate().filter(|(row, _)| *row != column) {
            let factor = other_weights[column];
            add_weighted(other_weights, &weights, factor);
            add_weighted(other_sum, &sum, factor);
        }
        sums[column] = (weights, sum);
    }
    for (index, (_, part)) in missing.into_iter().zip(sums) {
        real[index] = Some(part);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of `count` parts with its spares, the last part cut short.
    fn picture(count: usize) -> Vec<Option<Vec<u8>>> {
        let mut parts: Vec<Vec<u8>> =
            (0..count).map(|p| (0..40).map(|i| (p * 31 + i * i * 7 + 3) as u8).collect()).collect();
        if count > 1 {
            parts[count - 1].truncate(13);
        }
        let spares = spares(parts.iter().map(Vec::as_slice));
        parts.into_iter().chain(spares).map(Some).collect()
    }

    #[test]
    fn any_loss_no_larger_than_the_spares_is_made_good() {
        for count in [1, 2, 3, 7, 25, 104, 213] {
            let whole = picture(count);
            let spares = whole.len() - count;
            assert_eq!(spares, spares_for(count));
            for seed in 0..12 {
                let mut parts = whole.clone();
                // As many as can be spared, scattered differently every time.
                let mut at = seed;
                for _ in 0..spares {
                    while parts[at % whole.len()].is_none() {
                        at += 1;
                    }
                    parts[at % whole.len()] = None;
                    at += 7 + seed * 5;
                }
                assert!(restore(&mut parts, count), "{count} parts, seed {seed}");
                for (index, (restored, original)) in parts.iter().zip(&whole).take(count).enumerate() {
                    let (restored, original) = (restored.as_ref().unwrap(), original.as_ref().unwrap());
                    assert_eq!(&restored[..original.len()], &original[..], "part {index} of {count}");
                    assert!(restored[original.len()..].iter().all(|&byte| byte == 0));
                }
            }
        }
    }

    #[test]
    fn a_loss_beyond_the_spares_is_admitted() {
        let mut parts = picture(10);
        for part in &mut parts[2..6] {
            *part = None;
        }
        assert!(!restore(&mut parts, 10));
    }

    #[test]
    fn a_picture_too_large_for_the_code_goes_without() {
        assert_eq!(spares_for(255), 1);
        assert_eq!(spares_for(256), 0);
        assert_eq!(spares_for(1000), 0);
    }
}
