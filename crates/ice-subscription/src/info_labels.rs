// SPDX-License-Identifier: GPL-3.0-or-later

//! Provider-info labels in every supported provider language.
//!
//! The application language is not an input: one list covers all 16 languages
//! in `SUPPORTED_LANGUAGES` order. Each phrase carries a role, and the desktop
//! card formats amounts and dates from that role.
//!
//! A multi-word phrase, or a Han compound of three or more characters, is info
//! on its own. A bare word is info only when the value looks like panel data: a
//! size, a date, a URL, a day count, or a long-term token.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::Serialize;

/// What an embedded info line means. The card uses this instead of matching
/// words itself. `Meta` is a website, reset, or support line with no quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderInfoRole {
    Expiry,
    Remaining,
    Used,
    Quota,
    Meta,
}

impl ProviderInfoRole {
    fn bit(self) -> u8 {
        match self {
            Self::Expiry => 1,
            Self::Remaining => 2,
            Self::Used => 4,
            Self::Quota => 8,
            Self::Meta => 16,
        }
    }

    fn from_bits(bits: u8) -> Self {
        if bits & 1 != 0 {
            Self::Expiry
        } else if bits & 2 != 0 {
            Self::Remaining
        } else if bits & 4 != 0 {
            Self::Used
        } else if bits & 8 != 0 {
            Self::Quota
        } else {
            Self::Meta
        }
    }
}

/// One embedded info line, classified for the subscription card.
///
/// `text` is the provider's line, unchanged. `long_term` is true only when
/// the value is exactly a long-term token (`长期有效`, `无期限`, `forever`),
/// not when a shorter token sits inside a different word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClassifiedProviderLine {
    pub text: String,
    pub role: ProviderInfoRole,
    pub long_term: bool,
}

struct LabelSpec {
    text: &'static str,
    role: ProviderInfoRole,
}

/// Quota, expiry, plan, reset, website, support, subscription, and renewal
/// words. Spaces stay inside a phrase so a short word such as "de" never
/// becomes a keyword of its own.
const LABELS: &[LabelSpec] = &[
    // id
    LabelSpec {
        text: "sisa kuota",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "sisa",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "kuota",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "trafik",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "kedaluwarsa",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "berlaku",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "paket",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "atur ulang",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "hingga berikutnya",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "situs resmi",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "dukungan",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "langganan",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "perpanjangan",
        role: ProviderInfoRole::Meta,
    },
    // de
    LabelSpec {
        text: "restvolumen",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "datenvolumen",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "verkehr",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "verbleibend",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "ablauf",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "abgelaufen",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "tarif",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "zurücksetzung",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "bis zum nächsten",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "offizielle website",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "kundendienst",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "support",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "abonnement",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "verlängerung",
        role: ProviderInfoRole::Meta,
    },
    // en
    LabelSpec {
        text: "traffic",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "expire",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "expires",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "expiry",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "expired",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "expiration",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "used",
        role: ProviderInfoRole::Used,
    },
    LabelSpec {
        text: "remaining",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "reset",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "quota",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "available",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "website",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "official",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "subscribe",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "subscription",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "renew",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "renewal",
        role: ProviderInfoRole::Meta,
    },
    // es
    LabelSpec {
        text: "tráfico",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "restante",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "caducidad",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "vencimiento",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "fecha de vencimiento",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "paquete",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "reinicio",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "hasta el próximo",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "sitio oficial",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "soporte",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "suscripción",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "renovación",
        role: ProviderInfoRole::Meta,
    },
    // fr
    LabelSpec {
        text: "trafic",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "restant",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "expiration",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "abonnement",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "date d'expiration",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "forfait",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "réinitialisation",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "jusqu'à la prochaine",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "site officiel",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "assistance",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "renouvellement",
        role: ProviderInfoRole::Meta,
    },
    // pt-BR
    LabelSpec {
        text: "tráfego",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "validade",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "data de validade",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "expiração",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "pacote",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "redefinição",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "até a próxima",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "assinatura",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "renovação",
        role: ProviderInfoRole::Meta,
    },
    // vi
    LabelSpec {
        text: "lưu lượng",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "còn lại",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "hết hạn",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "gói cước",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "đặt lại",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "lần tới",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "trang chính thức",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "hỗ trợ",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "đăng ký",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "gia hạn",
        role: ProviderInfoRole::Meta,
    },
    // tr
    LabelSpec {
        text: "kalan",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "kota",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "bitiş",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "bitiş tarihi",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "sıfırlama",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "sonraki sıfırlama",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "resmi site",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "destek",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "abonelik",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "yenileme",
        role: ProviderInfoRole::Meta,
    },
    // ru
    LabelSpec {
        text: "остаток трафика",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "остаток",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "трафик",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "истекает",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "истечения",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "тариф",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "сброс",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "до следующего",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "официальный сайт",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "поддержка",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "подписка",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "продление",
        role: ProviderInfoRole::Meta,
    },
    // uk
    LabelSpec {
        text: "залишок трафіку",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "залишок",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "трафік",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "закінчується",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "закінчення",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "скидання",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "до наступного",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "офіційний сайт",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "підтримка",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "підписка",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "продовження",
        role: ProviderInfoRole::Meta,
    },
    // ar
    LabelSpec {
        text: "حركة المرور",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "المتبقي",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "انتهاء",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "الانتهاء",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "الباقة",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "إعادة التعيين",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "حتى التالي",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "الموقع الرسمي",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "الدعم",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "الاشتراك",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "التجديد",
        role: ProviderInfoRole::Meta,
    },
    // fa
    LabelSpec {
        text: "ترافیک",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "باقیمانده",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "انقضا",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "بسته",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "بازنشانی",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "تا بعدی",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "سایت رسمی",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "پشتیبانی",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "اشتراک",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "تمدید",
        role: ProviderInfoRole::Meta,
    },
    // ja
    LabelSpec {
        text: "残り通信量",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "残り",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "通信量",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "有効期限",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "期限切れ",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "プラン",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "リセット",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "次回まで",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "公式サイト",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "公式",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "サポート",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "購読",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "サブスク",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "更新料",
        role: ProviderInfoRole::Meta,
    },
    // ko
    LabelSpec {
        text: "남은 트래픽",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "잔여 트래픽",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "트래픽",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "잔여",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "만료",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "만료일",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "요금제",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "초기화",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "다음까지",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "공식 사이트",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "공식",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "고객센터",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "구독",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "연장",
        role: ProviderInfoRole::Meta,
    },
    // zh
    LabelSpec {
        text: "剩余流量",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "流量",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "剩余",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "到期",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "过期",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "有效期",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "套餐",
        role: ProviderInfoRole::Quota,
    },
    LabelSpec {
        text: "重置",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "距离下次",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "官网",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "客服",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "订阅",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "续费",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "已用",
        role: ProviderInfoRole::Used,
    },
    // zh-TW. Words shared with zh are not repeated.
    LabelSpec {
        text: "剩餘流量",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "剩餘",
        role: ProviderInfoRole::Remaining,
    },
    LabelSpec {
        text: "過期",
        role: ProviderInfoRole::Expiry,
    },
    LabelSpec {
        text: "距離下次",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "官網",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "訂閱",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "續費",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "重設",
        role: ProviderInfoRole::Meta,
    },
    LabelSpec {
        text: "方案",
        role: ProviderInfoRole::Quota,
    },
];

/// Date or time words that may sit on either end of a label (`到期时间`,
/// `Expire Date`, `Дата истечения`) and are not info by themselves.
const EDGE_WORDS: &[&str] = &[
    "tanggal",
    "datum",
    "date",
    "time",
    "fecha",
    "ngày",
    "tarihi",
    "дата",
    "تاريخ",
    "تاریخ",
    "日時",
    "시간",
    "时间",
    "日期",
    "時間",
];

/// Whole values that mean "no expiry". Matching is equality after
/// normalization, so `无限` does not claim `无限速` and `永久` does not
/// claim `非永久`. `无期限` and `无限期` are both listed: neither contains
/// the other.
const LONG_TERM_WORDS: &[&str] = &[
    "长期",
    "长期有效",
    "永久",
    "永久有效",
    "不过期",
    "永不过期",
    "无限",
    "无限期",
    "无期限",
    "無限",
    "無限期",
    "長期",
    "不過期",
    "無期限",
    "無限制",
    "never",
    "unlimited",
    "lifetime",
    "long-term",
    "forever",
    "selamanya",
    "tidak terbatas",
    "unbegrenzt",
    "unbefristet",
    "lebenslang",
    "niemals",
    "ilimitado",
    "nunca",
    "permanent",
    "illimité",
    "jamais",
    "à vie",
    "vitalício",
    "vĩnh viễn",
    "không giới hạn",
    "sınırsız",
    "süresiz",
    "бессрочно",
    "навсегда",
    "неограниченно",
    "безстроково",
    "назавжди",
    "необмежено",
    "غير محدود",
    "نامحدود",
    "دائمی",
    "無制限",
    "무제한",
    "영구",
    "무기한",
    "∞",
];

/// Unit that follows a count in a reset line (`距离下次重置剩余：19 天`).
const DAY_WORDS: &[&str] = &[
    "天", "日", "day", "days", "hari", "tag", "tage", "día", "días", "jour", "jours", "dia",
    "ngày", "gün", "день", "дня", "дней", "днів", "يوم", "روز", "일",
];

const SIZE_UNITS: &[&str] = &[
    "pib", "tib", "gib", "mib", "kib", "pb", "tb", "gb", "mb", "kb", "字节", "b",
];

/// Label/value separators providers use in info entries.
pub(crate) const INFO_SEPARATORS: [char; 4] = [':', '：', '|', '｜'];

struct Entry {
    role: ProviderInfoRole,
    /// A listed multi-word phrase, or a Han compound of at least three
    /// characters. Bare words are not phrases.
    phrase: bool,
}

struct Keyword {
    text: String,
    bit: u8,
}

struct Lexicon {
    entries: HashMap<String, Entry>,
    keywords: Vec<Keyword>,
    edges: Vec<String>,
    long_term: HashSet<String>,
    day_words: HashSet<String>,
}

fn lexicon() -> &'static Lexicon {
    static LEXICON: OnceLock<Lexicon> = OnceLock::new();
    LEXICON.get_or_init(|| {
        let mut entries = HashMap::new();
        for label in LABELS {
            let key = normalize_info_label(label.text);
            if key.is_empty() {
                continue;
            }
            entries.entry(key).or_insert(Entry {
                role: label.role,
                phrase: entry_is_phrase(label.text),
            });
        }
        let mut keywords: Vec<Keyword> = entries
            .iter()
            .map(|(text, entry)| Keyword {
                text: text.clone(),
                bit: entry.role.bit(),
            })
            .collect();
        keywords.sort_by_key(|keyword| std::cmp::Reverse(keyword.text.chars().count()));
        let mut edges: Vec<String> = EDGE_WORDS
            .iter()
            .map(|word| normalize_info_label(word))
            .filter(|word| !word.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        edges.sort_by_key(|edge| std::cmp::Reverse(edge.chars().count()));
        let long_term = LONG_TERM_WORDS
            .iter()
            .map(|word| normalize_info_label(word))
            .filter(|word| !word.is_empty())
            .collect();
        let day_words = DAY_WORDS
            .iter()
            .map(|word| normalize_info_label(word))
            .filter(|word| !word.is_empty())
            .collect();
        Lexicon {
            entries,
            keywords,
            edges,
            long_term,
            day_words,
        }
    })
}

/// A phrase is either several words, or a Han compound long enough that it
/// is not a bare noun like `流量` or `方案`.
fn entry_is_phrase(text: &str) -> bool {
    if text.chars().any(char::is_whitespace) {
        return true;
    }
    let mut count = 0;
    for ch in text.chars() {
        if !is_han(ch) {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn is_han(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch) || ('\u{3400}'..='\u{4DBF}').contains(&ch)
}

/// Fold letters that panels spell more than one way, then drop spaces,
/// hyphens, apostrophes, and combining marks so `Expire Date` and `到期时间`
/// are judged the same way.
pub(crate) fn normalize_info_label(label: &str) -> String {
    let mut out = String::new();
    for ch in label.chars() {
        let ch = match ch {
            'ك' => 'ک',
            'ي' | 'ى' | 'ی' => 'ی',
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            other => other,
        };
        if is_ignored(ch) {
            continue;
        }
        for lower in ch.to_lowercase() {
            if !is_ignored(lower) {
                out.push(lower);
            }
        }
    }
    out
}

fn is_ignored(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '-' | '_' | '\'' | '’' | 'ʼ' | '′' | '‐' | '‑' | '–' | '—' | 'ـ'
        )
        || ('\u{0300}'..='\u{036F}').contains(&ch)
        || ('\u{064B}'..='\u{065F}').contains(&ch)
}

/// Split `label: value` on the first separator. `None` when the line has no
/// separator. Later separators stay in the value (`10 GB | 100 GB`).
pub(crate) fn split_label_value(line: &str) -> Option<(&str, &str)> {
    let sep = line.find(INFO_SEPARATORS)?;
    let sep_len = line[sep..].chars().next()?.len_utf8();
    Some((line[..sep].trim(), line[sep + sep_len..].trim()))
}

/// True when this label/value pair is provider info rather than a proxy name.
pub(crate) fn label_names_provider_info(label: &str, value: &str) -> bool {
    let normalized = normalize_info_label(label);
    if normalized.is_empty() {
        return false;
    }
    let lex = lexicon();
    if let Some(entry) = lex.entries.get(&normalized) {
        return entry.phrase || value_looks_like_panel_data(value);
    }
    is_info_label(&normalized) && value_looks_like_panel_data(value)
}

/// True when `normalized` is one or more info words and nothing else.
///
/// A single date or time word may sit on either end (`到期时间`, `Expire Date`,
/// `Дата истечения`). That word alone is not a label.
pub(crate) fn is_info_label(normalized: &str) -> bool {
    if normalized.is_empty() {
        return false;
    }
    let lex = lexicon();
    if lex.entries.contains_key(normalized) || cover_bits(normalized, &lex.keywords).is_some() {
        return true;
    }
    strip_edge(normalized, lex).is_some()
}

/// Classify every stored info line. A line the lexicon does not recognize
/// becomes [`ProviderInfoRole::Meta`] so the card ignores it.
pub fn classify_provider_lines(lines: &[String]) -> Vec<ClassifiedProviderLine> {
    lines
        .iter()
        .map(|line| {
            let (label, value) = split_label_value(line).unwrap_or((line, ""));
            let role = role_of(&normalize_info_label(label)).unwrap_or(ProviderInfoRole::Meta);
            let long_term = role == ProviderInfoRole::Expiry && value_is_long_term(value);
            ClassifiedProviderLine {
                text: line.clone(),
                role,
                long_term,
            }
        })
        .collect()
}

fn role_of(normalized: &str) -> Option<ProviderInfoRole> {
    if normalized.is_empty() {
        return None;
    }
    let lex = lexicon();
    if let Some(entry) = lex.entries.get(normalized) {
        return Some(entry.role);
    }
    let core = strip_edge(normalized, lex).unwrap_or(normalized);
    if core.is_empty() {
        return None;
    }
    cover_bits(core, &lex.keywords).map(ProviderInfoRole::from_bits)
}

fn strip_edge<'a>(label: &'a str, lex: &Lexicon) -> Option<&'a str> {
    for edge in &lex.edges {
        if edge.len() >= label.len() {
            continue;
        }
        if let Some(rest) = label.strip_prefix(edge.as_str()) {
            if !rest.is_empty() && cover_bits(rest, &lex.keywords).is_some() {
                return Some(rest);
            }
        }
        if let Some(rest) = label.strip_suffix(edge.as_str()) {
            if !rest.is_empty() && cover_bits(rest, &lex.keywords).is_some() {
                return Some(rest);
            }
        }
    }
    None
}

fn cover_bits(label: &str, keywords: &[Keyword]) -> Option<u8> {
    fn rec(label: &str, keywords: &[Keyword]) -> Option<u8> {
        if label.is_empty() {
            return Some(0);
        }
        for keyword in keywords {
            if let Some(rest) = label.strip_prefix(keyword.text.as_str()) {
                if let Some(bits) = rec(rest, keywords) {
                    return Some(bits | keyword.bit);
                }
            }
        }
        None
    }
    if label.is_empty() {
        return None;
    }
    rec(label, keywords)
}

fn value_looks_like_panel_data(value: &str) -> bool {
    value_is_long_term(value)
        || value_has_size(value)
        || value_has_date(value)
        || value_has_url(value)
        || value_has_day_count(value)
}

fn value_is_long_term(value: &str) -> bool {
    let normalized = normalize_info_label(value);
    !normalized.is_empty() && lexicon().long_term.contains(&normalized)
}

fn value_has_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("https://") || lower.contains("http://")
}

fn value_has_size(value: &str) -> bool {
    let lower: String = value.chars().flat_map(|ch| ch.to_lowercase()).collect();
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let rest: String = chars[i..].iter().collect();
            if SIZE_UNITS.iter().any(|unit| unit_at_boundary(&rest, unit)) {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

fn unit_at_boundary(rest: &str, unit: &str) -> bool {
    let Some(after) = rest.strip_prefix(unit) else {
        return false;
    };
    !after.chars().next().is_some_and(char::is_alphanumeric)
}

fn value_has_date(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i - start == 4 && date_after_year(&chars, i) {
            return true;
        }
    }
    false
}

fn date_after_year(chars: &[char], index: usize) -> bool {
    let Some(sep) = chars.get(index).copied() else {
        return false;
    };
    if matches!(sep, '-' | '/' | '.') {
        return numeric_month_day(&chars[index + 1..]);
    }
    if sep == '年' {
        return chinese_month_day(&chars[index + 1..]);
    }
    false
}

fn numeric_month_day(chars: &[char]) -> bool {
    let (month, rest) = take_digits(chars, 2);
    if !(1..=2).contains(&month) {
        return false;
    }
    let Some(sep) = rest.first().copied() else {
        return false;
    };
    if !matches!(sep, '-' | '/' | '.') {
        return false;
    }
    let (day, _) = take_digits(&rest[1..], 2);
    (1..=2).contains(&day)
}

fn chinese_month_day(chars: &[char]) -> bool {
    let (month, rest) = take_digits(chars, 2);
    if !(1..=2).contains(&month) || rest.first().copied() != Some('月') {
        return false;
    }
    let (day, rest) = take_digits(&rest[1..], 2);
    (1..=2).contains(&day) && rest.first().copied() == Some('日')
}

fn take_digits(chars: &[char], max: usize) -> (usize, &[char]) {
    let mut count = 0;
    while count < max && count < chars.len() && chars[count].is_ascii_digit() {
        count += 1;
    }
    (count, &chars[count..])
}

fn value_has_day_count(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        if start == i {
            continue;
        }
        let token: String = chars[start..i].iter().collect();
        if lexicon().day_words.contains(&normalize_info_label(&token)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_label_and_edge_word_normalizes_to_a_word() {
        for word in LABELS
            .iter()
            .map(|label| label.text)
            .chain(EDGE_WORDS.iter().copied())
        {
            let normalized = normalize_info_label(word);
            assert!(!normalized.is_empty(), "{word}");
            assert!(
                !normalized.chars().any(char::is_whitespace),
                "{word} -> {normalized}"
            );
        }
    }

    #[test]
    fn an_edge_word_alone_is_not_a_label() {
        for word in EDGE_WORDS {
            let normalized = normalize_info_label(word);
            assert!(
                !is_info_label(&normalized),
                "{word} -> {normalized} must not be info on its own"
            );
        }
    }

    #[test]
    fn arabic_and_persian_spellings_of_the_same_word_fold_together() {
        assert_eq!(
            normalize_info_label("تاريخ انقضا"),
            normalize_info_label("تاریخ انقضا")
        );
    }

    #[test]
    fn duplicate_phrases_keep_one_role() {
        let mut seen = HashMap::<String, ProviderInfoRole>::new();
        for label in LABELS {
            let key = normalize_info_label(label.text);
            if let Some(previous) = seen.insert(key.clone(), label.role) {
                assert_eq!(previous, label.role, "{key}");
            }
        }
    }

    #[test]
    fn a_bare_word_needs_panel_data_and_a_phrase_does_not() {
        assert!(label_names_provider_info("剩余流量", "IEPL"));
        assert!(label_names_provider_info("fecha de vencimiento", "pronto"));
        assert!(label_names_provider_info("остаток трафика", "notes"));
        assert!(label_names_provider_info("有效期", "2026-09-26"));
        assert!(!label_names_provider_info("Kota", "Jakarta"));
        assert!(!label_names_provider_info("Support", "Backup"));
        assert!(!label_names_provider_info("Tarif", "DE"));
        assert!(!label_names_provider_info("Paket", "SG"));
        assert!(!label_names_provider_info("Sisa", "HK"));
        assert!(!label_names_provider_info("方案", "IEPL"));
        assert!(!label_names_provider_info("公式", "JP"));
        assert!(!label_names_provider_info("Reset-Traffic", "SG-01"));
        assert!(!label_names_provider_info("Reset Time", "03:00"));
        assert!(label_names_provider_info("Traffic", "10 GB | 100 GB"));
        assert!(label_names_provider_info("Expire Date", "2026-01-01"));
        assert!(label_names_provider_info("Sisa kuota", "10 GB"));
        assert!(label_names_provider_info("已用", "1 GB | 2 GB"));
        assert!(label_names_provider_info("官网", "https://example.com"));
        assert!(label_names_provider_info("距离下次重置剩余", "19 天"));
        assert!(label_names_provider_info("套餐到期", "长期有效"));
    }

    #[test]
    fn long_term_matches_the_whole_value() {
        let lines = [
            "套餐到期：长期有效",
            "过期：无期限",
            "过期：无限期",
            "過期：無期限",
            "Expire: forever",
            "Expire: long-term",
            "Expire: long term",
        ];
        for line in lines {
            let class = classify_provider_lines(&[line.to_string()]);
            assert!(class[0].long_term, "{line}");
        }
        for line in [
            "过期：非永久",
            "过期：无限速",
            "过期：无限流量",
            "Expire: not unlimited",
            "Expire: nevertheless",
        ] {
            let class = classify_provider_lines(&[line.to_string()]);
            assert!(!class[0].long_term, "{line}");
        }
    }

    #[test]
    fn classify_assigns_one_role_per_line() {
        let lines = [
            "剩余流量：10 GB",
            "Traffic: 10 GB | 100 GB",
            "Used: 1 GB | 2 GB",
            "已用：1 GB | 2 GB",
            "有效期：2026-09-26",
            "Expire Date: 2026-01-01",
            "套餐到期：长期有效",
            "距离下次重置剩余：19 天",
            "官网：https://example.com",
        ];
        let owned: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
        let class = classify_provider_lines(&owned);
        let roles: Vec<_> = class.iter().map(|line| line.role).collect();
        assert_eq!(
            roles,
            vec![
                ProviderInfoRole::Remaining,
                ProviderInfoRole::Quota,
                ProviderInfoRole::Used,
                ProviderInfoRole::Used,
                ProviderInfoRole::Expiry,
                ProviderInfoRole::Expiry,
                ProviderInfoRole::Expiry,
                ProviderInfoRole::Remaining,
                ProviderInfoRole::Meta,
            ]
        );
        assert!(class[6].long_term);
        assert!(!class[4].long_term);
    }
}
