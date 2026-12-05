//! Unicode 16 case-table and `Final_Sigma` consistency tests against `mm-natives`'s UCD.

#[cfg(feature = "unicodedata")]
mod tests {
    use mm_engine::strmeth::unicode_16_test::{
        char_class, char_is_lower, char_is_upper, is_case_after_16, is_ignorable_after_16,
        is_uncased_in_16, lower_str, probe_sigma,
    };
    use mm_natives::unicodedata::category_of;

    #[test]
    fn case_tables_are_unicode_16() {
        for c in (0..=0x10_FFFF).filter_map(char::from_u32) {
            let cat = category_of(u32::from(c));
            let cased = c.is_lowercase()
                || c.is_uppercase()
                || c.to_lowercase().ne(core::iter::once(c))
                || c.to_uppercase().ne(core::iter::once(c));
            let at = u32::from(c);
            if is_uncased_in_16(c) {
                assert_eq!(cat, "Cn", "U+{at:04X} is assigned in Unicode 16");
            } else if cased {
                assert_ne!(cat, "Cn", "U+{at:04X} is cased by core only");
            }
            let to_new =
                c.to_lowercase().any(is_uncased_in_16) || c.to_uppercase().any(is_uncased_in_16);
            assert!(
                !to_new || is_case_after_16(c),
                "U+{at:04X} maps to a code point new after 16"
            );
            assert!(
                !is_case_after_16(c) || is_uncased_in_16(c) || to_new,
                "U+{at:04X} need not be listed"
            );
            assert!(cat != "Ll" || char_is_lower(c), "U+{at:04X} is Ll");
            assert!(cat != "Lu" || char_is_upper(c), "U+{at:04X} is Lu");
        }
    }

    #[test]
    fn final_sigma_is_unicode_16() {
        let (mut cache, mut misses) = ([(0u32, 0u8); 64], 0u64);
        for c in (0x80..=0x10_FFFF).filter_map(char::from_u32) {
            let (cat, at) = (category_of(u32::from(c)), u32::from(c));
            let (ign, cased) = char_class(c, &mut cache, &mut misses);
            match cat {
                "Cn" => assert!(!ign && !cased, "U+{at:04X} is unassigned in Unicode 16"),
                "Lu" | "Ll" | "Lt" => assert!(cased && !ign, "U+{at:04X} is cased"),
                "Mn" | "Me" | "Cf" | "Lm" | "Sk" => assert!(ign, "U+{at:04X} is ignorable"),
                _ => {}
            }
            if is_ignorable_after_16(c) {
                assert!(
                    cat == "Cn" && !is_uncased_in_16(c) && probe_sigma(&['A', c, 'Σ']),
                    "U+{at:04X} need not be listed"
                );
            }
            let (before, between) = (lower_str(&format!("{c}Σ")), lower_str(&format!("A{c}Σ")));
            assert_eq!(before.ends_with('ς'), cased, "U+{at:04X} before Σ");
            assert_eq!(
                between.ends_with('ς'),
                ign || cased,
                "U+{at:04X} between A and Σ"
            );
        }
        assert_eq!(lower_str("\u{295}Σ"), "\u{295}ς");
        assert_eq!(lower_str("A\u{1acf}Σ"), "a\u{1acf}σ");
        assert_eq!(lower_str("ΣAΣ'Σ.b"), "σaσ'σ.b");
        assert_eq!(lower_str("AΣ'.Σ :"), "aσ'.ς :");
    }
}
