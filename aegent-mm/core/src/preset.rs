use rust_decimal::Decimal;

use crate::binding::Binding;
use crate::numeric::{ceil_quotient, floor_quotient};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub lower: Decimal,
    pub upper: Decimal,
    pub spacing: Decimal,
}

pub fn band(centre: Decimal, band: Decimal, grids: u32, tick: Decimal) -> Option<Range> {
    if centre <= Decimal::ZERO
        || band <= Decimal::ZERO
        || band >= Decimal::ONE
        || grids < 2
        || tick <= Decimal::ZERO
    {
        return None;
    }
    let count = Decimal::from(grids);
    let width = Decimal::TWO * band * centre;
    let spacing = floor_quotient(width, count * tick) * tick;
    if spacing < tick {
        return None;
    }
    let half = spacing * count / Decimal::TWO;
    let lower = floor_quotient(centre - half + tick / Decimal::TWO, tick) * tick;
    if lower <= Decimal::ZERO {
        return None;
    }
    Some(Range {
        lower,
        upper: lower + spacing * count,
        spacing,
    })
}

pub fn smallest_quantity(binding: &Binding, lower: Decimal) -> Option<Decimal> {
    if lower <= Decimal::ZERO || binding.lot_step <= Decimal::ZERO {
        return None;
    }
    let lots = ceil_quotient(binding.min_notional, lower * binding.lot_step);
    Some(lots.max(Decimal::ONE) * binding.lot_step)
}
