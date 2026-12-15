use super::*;

// --- fundamentals ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Word,
    Phrase,
}

impl EntryKind {
    /// 数据库里 `kind` 列的字面量；catalog 与 lexicon 两侧共用同一组取值。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Phrase => "phrase",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "word" => Some(Self::Word),
            "phrase" => Some(Self::Phrase),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    Common,
    Uk,
    Us,
}

impl Dialect {
    /// 解析方言字面量；与序列化取值（`common` / `uk` / `us`）同口径。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "common" => Some(Self::Common),
            "uk" => Some(Self::Uk),
            "us" => Some(Self::Us),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Common => "common",
            Self::Uk => "uk",
            Self::Us => "us",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
/// `distinguish` 词条由管理员选择的主词侧；用于主词展示顺序及后续方言内容初始化，
/// 不要求与内置词典的命中方言相同。
pub enum SourceDialect {
    Uk,
    Us,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextOrigin {
    Dictionary,
    Converted,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
/// 英美主词。检测响应中的值是建议；创建 matched 草稿时，管理员可选择任一模式并编辑
/// 各侧拼写。服务端仍会规范化并拒绝空值或非法结构。
pub enum WordHeadwordsV2 {
    Unified {
        common: String,
    },
    Distinguish {
        uk: String,
        us: String,
        /// 管理员决定的主词侧，而不是不可修改的词典检测结论。
        source_dialect: SourceDialect,
    },
}

// --- rich text ---

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RichTextSpan {
    pub start: usize,
    pub end: usize,
    #[serde(rename = "type")]
    pub kind: RichTextSpanKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RichTextSpanKind {
    Bold,
    Blue,
}

/// 语音编辑器的「语法结构」三分类。
///
/// `Strong` 是三分类落地之前的存量取值，读到时按「核心词」理解；新内容只写
/// `Function` / `Core` / `Grammar`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RichTextEmphasisLevel {
    Strong,
    Function,
    Core,
    Grammar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RichTextPhonemeAlphabet {
    Ipa,
    Ups,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RichTextHighlightColor {
    Yellow,
    Green,
    Pink,
    Blue,
    Orange,
}

/// 连读两端各自的宽度默认一个码点，也就是加宽度字段之前的形状。
pub(crate) const fn liaison_anchor_len_default() -> usize {
    1
}

/// 默认宽度不上 wire：存量内容重新序列化后逐字节不变，内容哈希才不会整体漂移。
pub(crate) fn is_liaison_anchor_len_default(value: &usize) -> bool {
    *value == liaison_anchor_len_default()
}

pub(crate) fn liaison_adjustment_is_zero(value: &i8) -> bool {
    *value == 0
}

pub(crate) fn deserialize_liaison_offset<'de, D>(deserializer: D) -> Result<i8, D::Error>
where
    D: Deserializer<'de>,
{
    let value = i8::deserialize(deserializer)?;
    if (-100..=100).contains(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "liaison offset must be between -100 and 100",
        ))
    }
}

/// 显式碗形布局。空对象表示推荐；缺少 bowl 的旧弧继续按原算法绘制。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LiaisonBowl {
    #[serde(
        default,
        deserialize_with = "deserialize_liaison_offset",
        skip_serializing_if = "liaison_adjustment_is_zero"
    )]
    #[schema(default = 0, minimum = -100, maximum = 100)]
    pub curve_pct: i8,
    /// 弧顶在可移动范围内的水平偏移，负值向左，正值向右。
    #[serde(
        default,
        deserialize_with = "deserialize_liaison_offset",
        skip_serializing_if = "liaison_adjustment_is_zero"
    )]
    #[schema(default = 0, minimum = -100, maximum = 100)]
    pub apex_pct: i8,
    #[serde(
        default,
        deserialize_with = "deserialize_liaison_offset",
        skip_serializing_if = "liaison_adjustment_is_zero"
    )]
    #[schema(default = 0, minimum = -100, maximum = 100)]
    pub left_tip_pct: i8,
    #[serde(
        default,
        deserialize_with = "deserialize_liaison_offset",
        skip_serializing_if = "liaison_adjustment_is_zero"
    )]
    #[schema(default = 0, minimum = -100, maximum = 100)]
    pub right_tip_pct: i8,
    /// 左端点在锚点内的水平行程百分比，负值向左，正值向右。
    #[serde(
        default,
        deserialize_with = "deserialize_liaison_offset",
        skip_serializing_if = "liaison_adjustment_is_zero"
    )]
    #[schema(default = 0, minimum = -100, maximum = 100)]
    pub left_tip_x_pct: i8,
    /// 右端点在锚点内的水平行程百分比，负值向左，正值向右。
    #[serde(
        default,
        deserialize_with = "deserialize_liaison_offset",
        skip_serializing_if = "liaison_adjustment_is_zero"
    )]
    #[schema(default = 0, minimum = -100, maximum = 100)]
    pub right_tip_x_pct: i8,
}

pub(crate) fn deserialize_liaison_bowl<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<LiaisonBowl>, D::Error> {
    use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};

    struct BowlObject;
    impl<'de> Visitor<'de> for BowlObject {
        type Value = LiaisonBowl;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a liaison bowl object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            LiaisonBowl::deserialize(MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(BowlObject).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RichTextAnnotation {
    Emphasis {
        start: usize,
        end: usize,
        level: RichTextEmphasisLevel,
    },
    Phoneme {
        start: usize,
        end: usize,
        alphabet: RichTextPhonemeAlphabet,
        phoneme: String,
    },
    SayAs {
        start: usize,
        end: usize,
        interpret_as: String,
    },
    Sub {
        start: usize,
        end: usize,
        alias: String,
    },
    Liaison {
        start: usize,
        end: usize,
        /// 起点锚点的宽度：锚点占 `[start, start + start_len)`。
        #[serde(
            default = "liaison_anchor_len_default",
            skip_serializing_if = "is_liaison_anchor_len_default"
        )]
        #[schema(default = 1, minimum = 1)]
        start_len: usize,
        /// 终点锚点的宽度：锚点占 `[end - end_len, end)`。
        #[serde(
            default = "liaison_anchor_len_default",
            skip_serializing_if = "is_liaison_anchor_len_default"
        )]
        #[schema(default = 1, minimum = 1)]
        end_len: usize,
        /// 左半弧在可调高度内的偏移百分比，正值向上。
        #[serde(
            default,
            deserialize_with = "deserialize_liaison_offset",
            skip_serializing_if = "liaison_adjustment_is_zero"
        )]
        #[schema(default = 0, minimum = -100, maximum = 100)]
        left_offset_pct: i8,
        /// 右半弧在可调高度内的偏移百分比，正值向上。
        #[serde(
            default,
            deserialize_with = "deserialize_liaison_offset",
            skip_serializing_if = "liaison_adjustment_is_zero"
        )]
        #[schema(default = 0, minimum = -100, maximum = 100)]
        right_offset_pct: i8,
        #[serde(
            default,
            deserialize_with = "deserialize_liaison_bowl",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false)]
        bowl: Option<LiaisonBowl>,
    },
    Highlight {
        start: usize,
        end: usize,
        color: RichTextHighlightColor,
    },
    Pause {
        at: usize,
        duration_ms: u32,
    },
    Italic {
        start: usize,
        end: usize,
    },
    Bold {
        start: usize,
        end: usize,
    },
    Underline {
        start: usize,
        end: usize,
    },
}

impl RichTextAnnotation {
    /// 排序与语音身份跟随锚点，不受显示偏移影响。
    pub(crate) fn liaison_without_adjustments(&self) -> Option<Self> {
        match *self {
            Self::Liaison {
                start,
                end,
                start_len,
                end_len,
                left_offset_pct,
                right_offset_pct,
                bowl,
            } if left_offset_pct != 0 || right_offset_pct != 0 || bowl.is_some() => {
                Some(Self::Liaison {
                    start,
                    end,
                    start_len,
                    end_len,
                    left_offset_pct: 0,
                    right_offset_pct: 0,
                    bowl: None,
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RichTextV1 {
    pub version: u8,
    pub text: String,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub spans: Vec<RichTextSpan>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub liaisons: Vec<usize>,
}

fn deserialize_vec_or_null<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RichTextV2 {
    pub version: u8,
    pub text: String,
    pub annotations: Vec<RichTextAnnotation>,
}

impl RichTextV2 {
    pub(crate) fn strip_liaison_adjustments(&mut self) {
        for annotation in &mut self.annotations {
            if let Some(automatic) = annotation.liaison_without_adjustments() {
                *annotation = automatic;
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum RichText {
    V1(RichTextV1),
    V2(RichTextV2),
}

impl RichText {
    pub fn empty() -> Self {
        Self::V1(RichTextV1 {
            version: 1,
            text: String::new(),
            spans: Vec::new(),
            liaisons: Vec::new(),
        })
    }

    pub fn text(&self) -> &str {
        match self {
            Self::V1(value) => &value.text,
            Self::V2(value) => &value.text,
        }
    }

    pub fn version(&self) -> u8 {
        match self {
            Self::V1(value) => value.version,
            Self::V2(value) => value.version,
        }
    }
}
