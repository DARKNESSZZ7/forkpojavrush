//! Fuzz-style check: random and cut sign-in mail never panics `verification_code`. Seeded, so a
//! failure repeats.

use hyperbox_core::contract::model::MessageBody;
use hyperbox_otp::verification_code;

/// xorshift64*: small, seeded, good enough to pick bytes.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Pieces of sign-in mail in a random order, cut at a random byte.
#[test]
fn a_verification_code_search_never_panics() {
    const PIECES: &[&str] = &[
        "<",
        ">",
        "</",
        "<!--",
        "-->",
        "<div style=\"display:none",
        "\">",
        "<td>",
        "<style",
        "&#",
        "&#x110000;",
        "&eacute;",
        "&",
        ";",
        " ",
        "\n",
        "-",
        "G-",
        ":",
        ".",
        "1",
        "482913",
        "482 913",
        "AB12-CD34",
        "٤٨",
        "４",
        "验证码",
        "是",
        "é",
        "e\u{301}",
        "\u{202A}",
        "İ",
        "🙂",
        "your code is",
        "verification code",
        "is your code",
        "Re:",
        "OTP",
        "%",
        "checkout",
        "expires in 10 minutes",
        "©",
    ];
    let mut rng = Rng(0x5eed_0004);
    for _ in 0..4_000 {
        let mut mail = String::from("Your verification code ");
        for _ in 0..rng.below(24) {
            mail.push_str(PIECES[rng.below(PIECES.len())]);
        }
        let cut = rng.below(mail.len());
        let subject: String = mail.chars().take(cut).collect();
        for (text, html) in [(Some(mail.clone()), None), (None, Some(mail.clone()))] {
            let body = MessageBody {
                text,
                html,
                missing: false,
            };
            if let Some(code) = verification_code(&subject, &body) {
                assert!((4..=11).contains(&code.len()), "{code}");
                assert!(code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
            }
        }
    }
}
