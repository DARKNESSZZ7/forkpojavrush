//! The sign-in code of a mail. Every mail here is made up, in the wording that such mail uses.

use hyperbox_core::contract::model::MessageBody;
use hyperbox_otp::verification_code;

fn text(subject: &str, text: &str) -> Option<String> {
    let body = MessageBody {
        text: Some(text.into()),
        ..MessageBody::default()
    };
    verification_code(subject, &body)
}

fn html(subject: &str, html: &str) -> Option<String> {
    let body = MessageBody {
        html: Some(html.into()),
        ..MessageBody::default()
    };
    verification_code(subject, &body)
}

/// Checks all the cases before it fails, to show every wrong one.
fn check(cases: &[(&str, &str, Option<&str>)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(subject, body, wanted)| {
            let got = text(subject, body);
            (got.as_deref() != *wanted).then(|| format!("{subject:?}: {got:?}, not {wanted:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn finds_the_code_in_the_usual_places() {
    check(&[
        (
            "Your verification code",
            "Your code is 482913. It expires in 10 minutes.",
            Some("482913"),
        ),
        (
            "482913 is your Example code",
            "Use it to sign in. Do not share it with anyone.",
            Some("482913"),
        ),
        (
            "Example",
            "Use this code to sign in to Example:\n\n482913\n\nThis code expires in 10 minutes.",
            Some("482913"),
        ),
        (
            "Sign in to Example",
            "Enter the code below to log in.\n7391\nIf you did not request this, ignore this email.",
            Some("7391"),
        ),
        (
            "Example verification",
            "To confirm it's you, please enter 264690 as One-Time Password (OTP).\nDo not share it.",
            Some("264690"),
        ),
        (
            "Your single-use code",
            "We received your request for a single-use code.\nYour single-use code is: 48291375",
            Some("48291375"),
        ),
        (
            "Your sign-in code",
            "Hello Sara,\nsign-in code:  \n  482913\nThanks",
            Some("482913"),
        ),
    ]);
}

#[test]
fn reads_every_shape_of_code() {
    let mail = |code: &str| {
        text(
            "Your login code",
            &format!("Enter this code to log in:\n{code}\nIt expires in 5 minutes."),
        )
    };
    for (written, wanted) in [
        ("482 913", "482913"),
        ("482-913", "482913"),
        ("48 29 13", "482913"),
        ("4829 1375", "48291375"),
        ("4 8 2 9 1 3", "482913"),
        ("G-482913", "482913"),
        ("\"482913\"", "482913"),
        ("K7QX2M", "K7QX2M"),
        ("K7QX-2MRT", "K7QX-2MRT"),
        ("aB3xY9", "aB3xY9"),
        ("٤٨٢٩١٣", "482913"),
        ("４８２９１３", "482913"),
        ("\u{202A}482\u{200B}913\u{202C}", "482913"),
    ] {
        assert_eq!(mail(written).as_deref(), Some(wanted), "{written}");
    }
}

#[test]
fn reads_many_languages() {
    check(&[
        (
            "Código de verificación",
            "Tu código de verificación es 482913. Caduca en 10 minutos.",
            Some("482913"),
        ),
        (
            "Seu código de acesso",
            "Use o código abaixo para entrar:\n482913\nNão compartilhe este código.",
            Some("482913"),
        ),
        (
            "Votre code de vérification",
            "Voici votre code de connexion :\n482913\nIl expire dans 10 minutes.",
            Some("482913"),
        ),
        (
            "Dein Bestätigungscode",
            "Dein Bestätigungscode lautet: 482913\nEr ist 10 Minuten gültig.",
            Some("482913"),
        ),
        (
            "Codice di verifica",
            "Il tuo codice di verifica è 482913.\nScade tra 10 minuti.",
            Some("482913"),
        ),
        (
            "Je verificatiecode",
            "Je verificatiecode is 482913. Deel deze code met niemand.",
            Some("482913"),
        ),
        (
            "Kod weryfikacyjny",
            "Twój kod weryfikacyjny to 482913. Kod jest ważny 10 minut.",
            Some("482913"),
        ),
        (
            "Doğrulama kodunuz",
            "Doğrulama kodunuz: 482913\nKod 10 dakika geçerlidir.",
            Some("482913"),
        ),
        (
            "Din verifieringskod",
            "Din engångskod är 482913. Den är giltig i 10 minuter.",
            Some("482913"),
        ),
        (
            "Ověřovací kód",
            "Váš ověřovací kód je:\n482913\nPlatí 10 minut.",
            Some("482913"),
        ),
        (
            "Kode verifikasi Anda",
            "Kode verifikasi Anda:\n482913\nJangan bagikan kode ini.",
            Some("482913"),
        ),
        (
            "Mã xác minh",
            "Mã xác minh của bạn là: 482913\nMã có hiệu lực trong 10 phút.",
            Some("482913"),
        ),
        (
            "Код подтверждения",
            "Ваш код подтверждения: 482913. Никому не сообщайте его.",
            Some("482913"),
        ),
        (
            "Код підтвердження",
            "Ваш код підтвердження:\n482913\nКод дійсний 10 хвилин.",
            Some("482913"),
        ),
        (
            "رمز التحقق",
            "رمز التحقق الخاص بك هو ٤٨٢٩١٣. لا تشارك هذا الرمز مع أحد.",
            Some("482913"),
        ),
        (
            "קוד אימות",
            "קוד האימות שלך:\n482913\nהקוד בתוקף ל-10 דקות",
            Some("482913"),
        ),
        (
            "登录验证码",
            "您的验证码是482913，10分钟内有效，请勿泄露给他人。",
            Some("482913"),
        ),
        (
            "驗證碼通知",
            "您的驗證碼：482913，請勿將驗證碼告訴他人。",
            Some("482913"),
        ),
        (
            "認証コードのお知らせ",
            "認証コード：482913\n有効期限は10分です。",
            Some("482913"),
        ),
        (
            "인증번호 안내",
            "인증번호는 다음과 같습니다.\n482913\n10분 동안 유효합니다.",
            Some("482913"),
        ),
        ("รหัสยืนยันของคุณ", "รหัสยืนยันของคุณคือ\n482913", Some("482913")),
    ]);
}

#[test]
fn other_codes_and_numbers_are_not_sign_in_codes() {
    check(&[
        (
            "20% off for you",
            "Use code SAVE20 at checkout. Verify your email for free shipping.",
            None,
        ),
        (
            "Your discount code",
            "Your discount code is WELCOME10. Valid for 24 hours. Sign in to use it.",
            None,
        ),
        (
            "Your order",
            "Order number: 48291375\nTracking code: 99812734\nSign in to see your order.",
            None,
        ),
        (
            "Webinar on Tuesday",
            "Join the Zoom meeting\nMeeting ID: 482 9131 2211\nPasscode: 482913",
            None,
        ),
        (
            "Payment receipt",
            "Amount\nAED 1500.00\nAuthorisation code\n482913\nSign in to see the receipt.",
            None,
        ),
        (
            "Your statement",
            "Open the attachment with your date of birth. The password is: 30061981. Do not share it.",
            None,
        ),
        (
            "New sign-in to your account",
            "We noticed a new sign-in on 12 March 2026 from 192.0.2.44. If this was not you, call 555 0100.",
            None,
        ),
        (
            "Confirm your email",
            "Open this link to verify your email: https://example.com/verify?code=482913\nThe link expires in 10 minutes.",
            None,
        ),
        (
            "feat: two-step sign-in (ABC-1650)",
            "The verification code field works again.\nTicket\nABC-1650\n#1016",
            None,
        ),
        (
            "Login moves to Auth0",
            "Enter your email address and we will send you a one-time login code. We are moving to Auth0.",
            None,
        ),
        (
            "Sara sent you a gift",
            "Sign up and choose the amount you want.\n\
             It is valid for 24 hours.\nYour code: 482913",
            None,
        ),
        (
            "Your backup codes",
            "Keep your backup codes safe:\n4829 1375\n9981 2734\n1122 3344",
            None,
        ),
        ("Lunch", "The door code is 4829, see you at 12.", None),
        (
            "Reset your password",
            "Reset it in the next 30 minutes. © 2026 Example, 4829 Main Street.",
            None,
        ),
        ("", "", None),
    ]);
}

#[test]
fn takes_the_code_and_not_the_other_numbers() {
    check(&[
        (
            "Your login code",
            "Account 99812734\nYour login code is 482913.\nCall us: +1 555 010 9988\n© 2026 Example, 94107",
            Some("482913"),
        ),
        (
            "Verify your payment",
            "Your OTP for the payment of AED 1500.00 on the card ending 6618 is 482913. Do not share it.",
            Some("482913"),
        ),
        (
            "Your security code",
            "Requested at 10:4500 on 2026-12-28 from 192.0.2.44\nSecurity code: 482913",
            Some("482913"),
        ),
        (
            "Your security code",
            "Security code:\n482913\nThe code is valid for:\n15Min",
            Some("482913"),
        ),
    ]);
}

#[test]
fn two_codes_that_are_as_likely_give_none() {
    let body = "Your login codes:\n482913\n771204\nThey expire in 10 minutes.";
    assert_eq!(text("Your login code", body), None);
}

#[test]
fn a_reply_that_quotes_a_code_has_none() {
    let body = "Your verification code is 482913. It expires in 10 minutes.";
    assert_eq!(text("Re: Your verification code", body), None);
    let quoted = "It did not work.\n> Your verification code is 482913.";
    assert_eq!(text("Verification code problem", quoted), None);
}

#[test]
fn reads_the_html_as_the_reader_sees_it() {
    let page = |code: &str| {
        html(
            "Your code",
            &format!(
                "<html><head><title>x</title><style>.a{{width:999999}}</style></head><body>\
                 <div style=\"DISPLAY : none\">Preview 771204 <div>771204</div></div>\
                 <p>Your verification\n code is</p>{code}\
                 <p>It expires in 10&nbsp;minutes.</p></body></html>"
            ),
        )
    };
    for code in [
        "<h1>482913</h1>",
        "<b>482</b><b>913</b>",
        "<table><tr><td>4</td><td>8</td><td>2</td><td>9</td><td>1</td><td>3</td></tr></table>",
        "<td style='font-size:0'><span style='font-size:32px'>482913</span></td>",
        "<p>&#52;82913</p>",
        "<p>482913<br></p><a href='https://example.com/771204'>Sign in</a>",
        "<p>482913</p><p style='visibility:hidden'>771204</p>",
    ] {
        assert_eq!(page(code).as_deref(), Some("482913"), "{code}");
    }
    let accents = "<p>Tu c&oacute;digo de verificaci&oacute;n es <b>482913</b></p>";
    assert_eq!(
        html("Example: verifica tu cuenta", accents).as_deref(),
        Some("482913")
    );
}

#[test]
fn a_code_far_down_a_long_mail_is_not_searched_for() {
    let long = "Some news of the week.\n".repeat(5000);
    let body = format!("{long}Your verification code is 482913. It expires in 10 minutes.");
    assert_eq!(text("News", &body), None);
}
