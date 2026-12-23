//! Escada pura de pressão de VRAM para placas de ~8 GiB (ex.: RX 7600 em PCIe 3.0 x8).
//!
//! Inspirada na máquina de estados testável de `bogdy-gpu/src/ladder.rs` (VIctory Bogdy V2.7.0),
//! adaptada para `accounts::BudgetSample` e `evicted_vram` do RADV/amdgpu no Linux:
//! - Em links lentos (PCIe 3.0 x8, ~7,88 GB/s), o teto é `80%` (`SLOW_LINK_CEILING_PCT`) para
//!   agir **antes** que o kernel evicte memória de vídeo para a RAM do sistema.
//! - Em links rápidos, o teto é `88%` (`STANDARD_CEILING_PCT`).
//! - Histerese evita oscilação entre níveis: exige `CLIMB_GAP_SAMPLES` entre subidas
//!   (exceto primeiro degrau ou evicção ativa) e `CALM_SAMPLES` consecutivas abaixo de
//!   `ceiling - LEAVE_GAP_PCT` para descer um nível.

use super::accounts::BudgetSample;

pub const STANDARD_CEILING_PCT: u64 = 88;
pub const SLOW_LINK_CEILING_PCT: u64 = 80;
pub const LEAVE_GAP_PCT: u64 = 6;
pub const CLIMB_GAP_SAMPLES: u32 = 30;
pub const CALM_SAMPLES: u32 = 300;
/// Limite de orçamento para ativação automática em placas classe 8 GB (8,5 GiB).
pub const AUTO_BUDGET_MAX_BYTES: u64 = 8704 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum PressureLevel {
    Normal = 0,
    TrimOptional = 1,
    TightCompact = 2,
    AggressiveTrim = 3,
}

impl PressureLevel {
    fn up(self) -> Self {
        match self {
            Self::Normal => Self::TrimOptional,
            Self::TrimOptional => Self::TightCompact,
            Self::TightCompact | Self::AggressiveTrim => Self::AggressiveTrim,
        }
    }

    fn down(self) -> Self {
        match self {
            Self::Normal | Self::TrimOptional => Self::Normal,
            Self::TightCompact => Self::TrimOptional,
            Self::AggressiveTrim => Self::TightCompact,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VramLadder {
    ceiling_pct: u64,
    level: PressureLevel,
    since_climb: u32,
    calm_streak: u32,
}

impl VramLadder {
    pub fn new(ceiling_pct: u64) -> Self {
        Self {
            ceiling_pct: ceiling_pct.clamp(50, 98),
            level: PressureLevel::Normal,
            since_climb: CLIMB_GAP_SAMPLES,
            calm_streak: 0,
        }
    }

    /// Ativa automaticamente apenas para placas de até 8,5 GiB VRAM.
    pub fn for_budget(vram_total: u64, slow_link: bool) -> Option<Self> {
        if vram_total == 0 || vram_total > AUTO_BUDGET_MAX_BYTES {
            return None;
        }
        let ceiling = if slow_link {
            SLOW_LINK_CEILING_PCT
        } else {
            STANDARD_CEILING_PCT
        };
        Some(Self::new(ceiling))
    }

    pub fn ceiling_pct(&self) -> u64 {
        self.ceiling_pct
    }

    pub fn level(&self) -> PressureLevel {
        self.level
    }

    /// Atualiza a escada com uma amostra de memória. Retorna `Some((antes, depois))` ao mudar nível.
    pub fn update(&mut self, sample: BudgetSample) -> Option<(PressureLevel, PressureLevel)> {
        if sample.vram_total == 0 {
            return None;
        }
        let used_pct = sample.vram_used.saturating_mul(100) / sample.vram_total;
        let leave_pct = self.ceiling_pct.saturating_sub(LEAVE_GAP_PCT);
        let evicted = sample.evicted_vram > 0;
        let over_ceiling = evicted || used_pct >= self.ceiling_pct;

        if over_ceiling {
            self.calm_streak = 0;
            let immediate = evicted || self.level == PressureLevel::Normal;
            if self.level < PressureLevel::AggressiveTrim
                && (immediate || self.since_climb >= CLIMB_GAP_SAMPLES)
            {
                let prev = self.level;
                self.level = self.level.up();
                self.since_climb = 0;
                return Some((prev, self.level));
            }
            self.since_climb = self.since_climb.saturating_add(1);
            return None;
        }

        self.since_climb = self.since_climb.saturating_add(1);
        if used_pct <= leave_pct && self.level > PressureLevel::Normal {
            self.calm_streak = self.calm_streak.saturating_add(1);
            if self.calm_streak >= CALM_SAMPLES {
                let prev = self.level;
                self.level = self.level.down();
                self.calm_streak = 0;
                return Some((prev, self.level));
            }
        } else {
            self.calm_streak = 0;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn sample(used_mib: u64, evicted_mib: u64) -> BudgetSample {
        BudgetSample {
            vram_used: used_mib * MIB,
            vram_total: 8192 * MIB,
            gtt_used: 0,
            gtt_total: 0,
            evicted_vram: evicted_mib * MIB,
        }
    }

    #[test]
    fn vram_ladder_auto_enables_only_for_8gb_class_cards() {
        let rx7600 = VramLadder::for_budget(8192 * MIB, true).expect("8 GiB RX 7600 enables ladder");
        assert_eq!(rx7600.ceiling_pct(), SLOW_LINK_CEILING_PCT);
        assert_eq!(rx7600.level(), PressureLevel::Normal);

        let fast_8gb = VramLadder::for_budget(8192 * MIB, false).expect("8 GiB fast link enables ladder");
        assert_eq!(fast_8gb.ceiling_pct(), STANDARD_CEILING_PCT);

        assert!(VramLadder::for_budget(12288 * MIB, true).is_none());
        assert!(VramLadder::for_budget(0, true).is_none());
    }

    #[test]
    fn vram_ladder_climbs_at_slow_link_80_percent_and_eviction() {
        let mut ladder = VramLadder::for_budget(8192 * MIB, true).unwrap();

        // 79% stay Normal on PCIe 3.0 x8 (ceiling 80%).
        assert_eq!(ladder.update(sample(6470, 0)), None);
        assert_eq!(ladder.level(), PressureLevel::Normal);

        // 80% triggers immediate first climb to TrimOptional.
        assert_eq!(
            ladder.update(sample(6554, 0)),
            Some((PressureLevel::Normal, PressureLevel::TrimOptional))
        );

        // Subsequent non-eviction climbs respect CLIMB_GAP_SAMPLES.
        assert_eq!(ladder.update(sample(6800, 0)), None);
        assert_eq!(ladder.level(), PressureLevel::TrimOptional);

        // Kernel eviction bypasses gap and climbs immediately.
        assert_eq!(
            ladder.update(sample(6400, 64)),
            Some((PressureLevel::TrimOptional, PressureLevel::TightCompact))
        );
    }

    #[test]
    fn vram_ladder_hysteresis_prevents_oscillation_and_calms_down() {
        let mut ladder = VramLadder::new(SLOW_LINK_CEILING_PCT);
        assert_eq!(
            ladder.update(sample(6800, 0)),
            Some((PressureLevel::Normal, PressureLevel::TrimOptional))
        );

        // 75% is between leave line (74%) and ceiling (80%): stays at TrimOptional.
        for _ in 0..CALM_SAMPLES + 50 {
            assert_eq!(ladder.update(sample(6144, 0)), None);
        }
        assert_eq!(ladder.level(), PressureLevel::TrimOptional);

        // 74% for CALM_SAMPLES - 1 frames stays up; the CALM_SAMPLES-th drops back to Normal.
        for _ in 0..CALM_SAMPLES - 1 {
            assert_eq!(ladder.update(sample(6062, 0)), None);
        }
        assert_eq!(
            ladder.update(sample(6062, 0)),
            Some((PressureLevel::TrimOptional, PressureLevel::Normal))
        );
    }
}
