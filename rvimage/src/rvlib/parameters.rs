use std::{
    collections::{BTreeMap, HashMap, btree_map},
    fmt::{Debug, Display},
    mem,
    ops::Index,
    str::FromStr,
};

use rvimage_domain::{RvResult, TPtF, TPtS, rverr, to_rv};
use serde::{Deserialize, Serialize};

pub const PARAM_INTERVAL_SEPARATOR: &str = "-";
#[allow(clippy::needless_pass_by_value)]
fn interval_check<T>(val: T, min: &str, max: &str) -> RvResult<bool>
where
    T: PartialOrd + FromStr + Debug,
    <T as FromStr>::Err: Debug,
{
    let min = min.parse::<T>().map_err(to_rv)?;
    let max = max.parse::<T>().map_err(to_rv)?;
    Ok(val >= min && val <= max)
}
#[derive(Deserialize, Serialize, Clone, PartialEq, Debug)]
#[serde(untagged)]
pub enum ParamValUntagged {
    Float(Option<TPtF>),
    Int(Option<TPtS>),
    Str(String),
    Bool(bool),
}
#[derive(Deserialize, Serialize, Clone, PartialEq, Debug)]
pub enum ParamVal {
    Float(Option<TPtF>),
    Int(Option<TPtS>),
    Str(String),
    Bool(bool),
}

impl ParamVal {
    pub fn reset(self) -> Self {
        match self {
            ParamVal::Float(_) => Self::Float(None),
            ParamVal::Int(_) => Self::Int(None),
            ParamVal::Str(_) => Self::Str(String::new()),
            ParamVal::Bool(_) => Self::Bool(false),
        }
    }
    pub fn is_default(&self) -> bool {
        match self {
            ParamVal::Float(x) => x.is_none(),
            ParamVal::Int(x) => x.is_none(),
            ParamVal::Str(x) => x.is_empty(),
            ParamVal::Bool(x) => !x,
        }
    }
    pub fn in_domain_str(&self, domain_str: &str) -> RvResult<bool> {
        let mut min_max_str_it = domain_str.trim().split(PARAM_INTERVAL_SEPARATOR);
        let min_str = min_max_str_it.next().ok_or(rverr!("min not found"))?;
        let max_str = min_max_str_it.next().ok_or(rverr!("max not found"))?;
        macro_rules! unwrap_check {
            ($x:expr) => {
                if let Some(x) = $x {
                    interval_check(*x, min_str, max_str)?
                } else {
                    false
                }
            };
        }
        Ok(match self {
            ParamVal::Float(x) => unwrap_check!(x),
            ParamVal::Int(x) => unwrap_check!(x),
            _ => Err(rverr!(
                "in_domain_str not implemented for the type of {self}"
            ))?,
        })
    }
    #[allow(clippy::float_cmp)]
    pub fn corresponds_to_str(&self, attr_val: &str) -> RvResult<bool> {
        Ok(match self {
            ParamVal::Bool(b) => {
                let attr_val = attr_val.parse::<bool>().map_err(to_rv)?;
                b == &attr_val
            }
            ParamVal::Float(x) => {
                let attr_val = attr_val.parse::<TPtF>().map_err(to_rv)?;
                x == &Some(attr_val)
            }
            ParamVal::Int(x) => {
                let attr_val = attr_val.parse::<TPtS>().map_err(to_rv)?;
                x == &Some(attr_val)
            }
            ParamVal::Str(s) => {
                let attr_val = attr_val.parse::<String>().map_err(to_rv)?;
                s == &attr_val
            }
        })
    }
    pub fn from_strtype_default(value: &str) -> RvResult<Self> {
        let lc = value.trim().to_lowercase();
        if lc == "bool" {
            Ok(Self::Bool(false))
        } else if lc == "int" {
            Ok(Self::Int(None))
        } else if lc == "float" {
            Ok(Self::Float(None))
        } else if lc == "str" {
            Ok(Self::Str("".into()))
        } else {
            Err(rverr!("cannot create ParamVal from {value}"))
        }
    }
}

impl Display for ParamVal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParamVal::Float(val) => val.map(|val| write!(f, "{val}")).unwrap_or(write!(f, "")),
            ParamVal::Int(val) => val.map(|val| write!(f, "{val}")).unwrap_or(write!(f, "")),
            ParamVal::Str(val) => write!(f, "{val}"),
            ParamVal::Bool(val) => write!(f, "{val}"),
        }
    }
}
impl Default for ParamVal {
    fn default() -> Self {
        ParamVal::Int(None)
    }
}
impl From<ParamValUntagged> for ParamVal {
    fn from(attr_val: ParamValUntagged) -> Self {
        match attr_val {
            ParamValUntagged::Float(x) => ParamVal::Float(x),
            ParamValUntagged::Int(x) => ParamVal::Int(x),
            ParamValUntagged::Str(x) => ParamVal::Str(x),
            ParamValUntagged::Bool(x) => ParamVal::Bool(x),
        }
    }
}
impl From<TPtS> for ParamVal {
    fn from(n: TPtS) -> Self {
        ParamVal::Int(Some(n))
    }
}

impl From<TPtF> for ParamVal {
    fn from(x: TPtF) -> Self {
        ParamVal::Float(Some(x))
    }
}
impl From<bool> for ParamVal {
    fn from(x: bool) -> Self {
        ParamVal::Bool(x)
    }
}
impl From<String> for ParamVal {
    fn from(x: String) -> Self {
        ParamVal::Str(x)
    }
}
// just for deserialization
pub type ParamMapUntagged = HashMap<String, ParamValUntagged>;

/// Separates nested categories in a category path, e.g., `cat/sub`.
pub const CATEGORY_SEPARATOR: char = '/';

fn category_path_segments(path: &str) -> impl Iterator<Item = &str> {
    path.split(CATEGORY_SEPARATOR)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
/// E.g., ` cat/ sub/` becomes `cat/sub`.
pub fn normalize_category_path(path: &str) -> String {
    category_path_segments(path)
        .collect::<Vec<_>>()
        .join(&CATEGORY_SEPARATOR.to_string())
}

/// Entry of a [`CategorizedParamMap`]. A category always serializes to an object of objects,
/// so it cannot be confused with a parameter like `{"Int": 1}`.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum ParamNode {
    Param(ParamVal),
    Category(CategorizedParamMap),
}

/// Parameters in arbitrarily nested categories. Parameters without category are on the top
/// level. Names are unique within a category, including the names of its sub-categories.
/// Serialized as is, e.g., `{"a": {"Int": 1}, "cat": {"a": {"Bool": true}, "sub": {...}}}`.
/// A flat parameter map of older project files is valid and ends up without categories.
#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq)]
pub struct CategorizedParamMap {
    #[serde(flatten)]
    data: BTreeMap<String, ParamNode>,
}
impl CategorizedParamMap {
    /// The category at a path like `cat/sub`, the map itself for an empty path.
    pub fn get(&self, path: &str) -> Option<&Self> {
        category_path_segments(path).try_fold(self, |cat, segment| match cat.data.get(segment) {
            Some(ParamNode::Category(sub)) => Some(sub),
            _ => None,
        })
    }
    /// Like [`Self::get`] but missing categories are created.
    fn get_or_create(&mut self, path: &str) -> RvResult<&mut Self> {
        let mut cat = self;
        for segment in category_path_segments(path) {
            let node = cat
                .data
                .entry(segment.to_string())
                .or_insert_with(|| ParamNode::Category(Self::default()));
            cat = match node {
                ParamNode::Category(sub) => sub,
                ParamNode::Param(_) => Err(rverr!(
                    "cannot use '{segment}' of '{path}' as category, it is a parameter"
                ))?,
            };
        }
        Ok(cat)
    }
    pub fn param(&self, name: &str) -> Option<&ParamVal> {
        match self.data.get(name) {
            Some(ParamNode::Param(val)) => Some(val),
            _ => None,
        }
    }
    /// Names of parameters and sub-categories of this level.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.data.keys()
    }
    pub fn insert(&mut self, path: &str, name: String, val: ParamVal) -> RvResult<()> {
        self.get_or_create(path)?
            .data
            .insert(name, ParamNode::Param(val));
        Ok(())
    }
    /// Replaces the parameters of a category but keeps its sub-categories.
    pub fn set_params(&mut self, path: &str, params: ParamMap) -> RvResult<()> {
        let cat = self.get_or_create(path)?;
        let (_, categories) = mem::take(cat).into_parts();
        *cat = Self::from_parts(params, categories);
        self.remove_empty_categories();
        Ok(())
    }
    /// Splits the parameters of this level from its sub-categories.
    pub fn into_parts(self) -> (ParamMap, BTreeMap<String, Self>) {
        let mut params = ParamMap::new();
        let mut categories = BTreeMap::new();
        for (name, node) in self.data {
            match node {
                ParamNode::Param(val) => params.insert(name, val),
                ParamNode::Category(cat) => {
                    categories.insert(name, cat);
                }
            }
        }
        (params, categories)
    }
    /// Inverse of [`Self::into_parts`]. For names in both, the sub-category wins.
    pub fn from_parts(params: ParamMap, categories: BTreeMap<String, Self>) -> Self {
        let mut data = params
            .into_iter()
            .map(|(name, val)| (name, ParamNode::Param(val)))
            .collect::<BTreeMap<_, _>>();
        data.extend(
            categories
                .into_iter()
                .map(|(name, cat)| (name, ParamNode::Category(cat))),
        );
        Self { data }
    }
    pub fn remove_empty_categories(&mut self) {
        self.data.retain(|_, node| match node {
            ParamNode::Param(_) => true,
            ParamNode::Category(cat) => {
                cat.remove_empty_categories();
                !cat.data.is_empty()
            }
        });
    }
    /// Adds the categories and parameters of `other`. For entries in both, `other` wins
    /// unless both are categories, which are merged.
    pub fn merge(mut self, other: Self) -> Self {
        for (name, other_node) in other.data {
            let merged = match (self.data.remove(&name), other_node) {
                (Some(ParamNode::Category(cat)), ParamNode::Category(other_cat)) => {
                    ParamNode::Category(cat.merge(other_cat))
                }
                (_, other_node) => other_node,
            };
            self.data.insert(name, merged);
        }
        self
    }
}

// { attribute name: attribute value }
#[derive(Deserialize, Serialize, Debug, Clone, Default)]
pub struct ParamMap {
    #[serde(flatten)]
    data: BTreeMap<String, ParamVal>,
}
impl ParamMap {
    pub fn new() -> Self {
        Self {
            data: BTreeMap::new(),
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &ParamVal)> {
        self.data.iter()
    }
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut ParamVal)> {
        self.data.iter_mut()
    }
    pub fn insert(&mut self, name: String, val: ParamVal) {
        self.data.insert(name, val);
    }
    pub fn get(&self, name: &str) -> Option<&ParamVal> {
        self.data
            .iter()
            .find_map(|(n, v)| if n == name { Some(v) } else { None })
    }
    pub fn get_mut(&mut self, name: &str) -> Option<&mut ParamVal> {
        self.data
            .iter_mut()
            .find_map(|(n, v)| if n == name { Some(v) } else { None })
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.data.keys()
    }
    pub fn values(&self) -> impl Iterator<Item = &ParamVal> {
        self.data.values()
    }
    pub fn remove(&mut self, name: &str) -> Option<ParamVal> {
        self.data.remove(name)
    }
    pub fn contains(&self, name: &str) -> bool {
        self.data.iter().any(|(n, _)| n == name)
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}
impl From<&str> for ParamMap {
    fn from(value: &str) -> Self {
        let mut param_map = Self::default();
        for line in value.split('\n') {
            let mut split_iter = line.split(':');
            let n = split_iter.next();
            let t = split_iter.next().and_then(|t| t.split("=").next());
            if let (Some(n), Some(t)) = (n, t)
                && let Ok(pv) = ParamVal::from_strtype_default(
                    &t.replace(" ", "")
                        .replace("|None", "")
                        .replace("Optional[", "")
                        .replace("]", ""),
                )
            {
                param_map.insert(n.trim().into(), pv);
            }
        }
        param_map
    }
}
impl<const N: usize> From<[(String, ParamVal); N]> for ParamMap {
    fn from(data: [(String, ParamVal); N]) -> Self {
        Self {
            data: BTreeMap::from(data),
        }
    }
}
impl Index<&str> for ParamMap {
    type Output = ParamVal;
    fn index(&self, index: &str) -> &Self::Output {
        self.data
            .iter()
            .find_map(|(n, v)| if n == index { Some(v) } else { None })
            .unwrap_or_else(|| panic!("Attribute {index} not found"))
    }
}
impl IntoIterator for ParamMap {
    type Item = (String, ParamVal);
    type IntoIter = btree_map::IntoIter<String, ParamVal>;
    fn into_iter(self) -> Self::IntoIter {
        self.data.into_iter()
    }
}
impl Index<&String> for ParamMap {
    type Output = ParamVal;
    fn index(&self, index: &String) -> &Self::Output {
        &self[index.as_str()]
    }
}
impl From<HashMap<String, ParamValUntagged>> for ParamMap {
    fn from(data: HashMap<String, ParamValUntagged>) -> Self {
        Self {
            data: data
                .into_iter()
                .map(|(k, v)| (k, ParamVal::from(v)))
                .collect::<BTreeMap<_, _>>(),
        }
    }
}
impl PartialEq for ParamMap {
    fn eq(&self, other: &Self) -> bool {
        for (self_k, self_v) in &self.data {
            if let Some(other_v) = other.get(self_k) {
                match (self_v, other_v) {
                    (ParamVal::Float(Some(x1)), ParamVal::Float(Some(x2))) => {
                        if x1.is_finite() && x2.is_finite() && (x1 - x2).abs() > 1e-8 {
                            return false;
                        }

                        if x1.is_nan() && !x2.is_nan() || !x1.is_nan() && x2.is_nan() {
                            return false;
                        }
                    }
                    (v1, v2) => {
                        if v1 != v2 {
                            return false;
                        }
                    }
                }
            } else {
                return false;
            };
        }
        for other_k in other.data.keys() {
            if !self.data.contains_key(other_k) {
                return false;
            }
        }
        true
    }
}
impl Eq for ParamMap {}

pub fn merge_attrmaps(mut existing_map: ParamMap, new_map: ParamMap) -> ParamMap {
    for (new_name, new_val) in new_map {
        if let Some(existing_val) = existing_map.get_mut(&new_name) {
            if !new_val.is_default() {
                *existing_val = new_val;
            }
        } else {
            existing_map.insert(new_name, new_val);
        }
    }
    existing_map
}

#[test]
fn test_equal() {
    fn make(k: &str, v: ParamVal) -> ParamMap {
        ParamMap::from([(k.to_string(), v)])
    }
    let map1 = make("a", ParamVal::Float(Some(f64::NAN)));
    let map2 = make("a", ParamVal::Float(Some(f64::NAN)));
    assert_eq!(map1, map2);
    let map1 = make("a", ParamVal::Float(Some(f64::INFINITY)));
    let map2 = make("a", ParamVal::Float(Some(f64::INFINITY)));
    assert_eq!(map1, map2);
    let map1 = make("a", ParamVal::Float(Some(f64::INFINITY)));
    let map2 = make("a", ParamVal::Float(Some(f64::NAN)));
    assert_ne!(map1, map2);
    let map1 = make("a", ParamVal::Float(Some(0.1)));
    let map2 = make("a", ParamVal::Float(Some(0.1)));
    assert_eq!(map1, map2);
    let map2 = make("a", ParamVal::Float(Some(0.10000000001)));
    assert_eq!(map1, map2);
    let map2 = make("a", ParamVal::Float(Some(0.10001)));
    assert_ne!(map1, map2);
    let map2 = make("a", ParamVal::Int(Some(1)));
    assert_ne!(map1, map2);
    let map1 = make("a", ParamVal::Int(Some(1)));
    assert_eq!(map1, map2);
    let map2 = make("a", ParamVal::Int(Some(1)));
    assert_eq!(map1, map2);
    let map1 = make("a", ParamVal::Bool(true));
    assert_ne!(map1, map2);
    let map2 = make("a", ParamVal::Bool(true));
    assert_eq!(map1, map2);
    let map2 = make("a", ParamVal::Bool(false));
    assert_ne!(map1, map2);
    let map1 = make("a", ParamVal::Str("hello".into()));
    let map2 = make("a", ParamVal::Str("hello".into()));
    assert_eq!(map1, map2);
    let map1 = make("a", ParamVal::Str("hello".into()));
    let map2 = make("a", ParamVal::Str("hello1".into()));
    assert_ne!(map1, map2);
    let map1 = make("a", ParamVal::Str("hello".into()));
    let map2 = make("b", ParamVal::Str("hello".into()));
    assert_ne!(map1, map2);
    let map1 = make("a", ParamVal::Str("hello".into()));
    let mut map2 = make("a", ParamVal::Str("hello".into()));
    map2.insert("b".into(), ParamVal::Str("hello1".into()));
    assert_ne!(map1, map2);
}

#[test]
fn test_from_strtype() {
    let strtype = "a: int\nb:bool\nc:str\nd:float";
    let param_map = ParamMap::from(strtype);
    let reference = ParamMap::from([
        ("a".to_string(), ParamVal::Int(None)),
        ("b".to_string(), ParamVal::Bool(false)),
        ("d".to_string(), ParamVal::Float(None)),
        ("c".to_string(), ParamVal::Str("".into())),
    ]);
    assert_eq!(param_map, reference);
    let strtype = "a: int | None\nb: Optional[bool]\n#x\nc:str\nd:float";
    let param_map = ParamMap::from(strtype);
    let reference = ParamMap::from([
        ("a".to_string(), ParamVal::Int(None)),
        ("b".to_string(), ParamVal::Bool(false)),
        ("d".to_string(), ParamVal::Float(None)),
        ("c".to_string(), ParamVal::Str("".into())),
    ]);
    assert_eq!(param_map, reference);

    let strtype = r"   do_this_thing: bool
    do_another_thing: bool = False
    keep_a_region: bool | None = None
    # bla comments, bla (Responses API) instead of the
    # bla backends.
    worlds_to_keep : int | None = None
    n_things : int | None
";
    let param_map = ParamMap::from(strtype);
    let reference = ParamMap::from([
        ("do_this_thing".to_string(), ParamVal::Bool(false)),
        ("do_another_thing".to_string(), ParamVal::Bool(false)),
        ("keep_a_region".to_string(), ParamVal::Bool(false)),
        ("worlds_to_keep".to_string(), ParamVal::Int(None)),
        ("n_things".to_string(), ParamVal::Int(None)),
    ]);
    assert_eq!(param_map, reference);
}

#[test]
fn test_categorized_param_map_serde() {
    let mut cpm = CategorizedParamMap::default();
    cpm.insert("cat/ sub/", "a".to_string(), ParamVal::from(true))
        .unwrap();
    cpm.insert("cat", "Int".to_string(), ParamVal::from(2))
        .unwrap();
    cpm.insert(" ", "a".to_string(), ParamVal::from(1)).unwrap();
    let s = serde_json::to_string(&cpm).unwrap();
    assert_eq!(
        s,
        r#"{"a":{"Int":1},"cat":{"Int":{"Int":2},"sub":{"a":{"Bool":true}}}}"#
    );
    let deserialized: CategorizedParamMap = serde_json::from_str(&s).unwrap();
    assert_eq!(deserialized, cpm);
    assert_eq!(
        cpm.get("cat/sub").and_then(|c| c.param("a")),
        Some(&ParamVal::from(true))
    );
    // a parameter cannot be used as category
    assert!(
        cpm.insert("a/x", "b".to_string(), ParamVal::from(1))
            .is_err()
    );

    // sub-categories are kept, empty categories removed
    cpm.set_params("cat", ParamMap::new()).unwrap();
    assert!(cpm.get("cat/sub").is_some());
    cpm.set_params("cat/sub", ParamMap::new()).unwrap();
    assert!(cpm.get("cat").is_none());

    // flat parameter maps of older project files
    let legacy = r#"{"a": {"Int": 3}, "b": {"Float": null}}"#;
    let deserialized: CategorizedParamMap = serde_json::from_str(legacy).unwrap();
    let mut reference = CategorizedParamMap::default();
    reference
        .insert("", "a".to_string(), ParamVal::from(3))
        .unwrap();
    reference
        .insert("", "b".to_string(), ParamVal::Float(None))
        .unwrap();
    assert_eq!(deserialized, reference);
}

#[test]
fn test_categorized_merge() {
    let mut current = CategorizedParamMap::default();
    current
        .insert("", "a".to_string(), ParamVal::from(1))
        .unwrap();
    current
        .insert("cat", "b".to_string(), ParamVal::from(2))
        .unwrap();
    current
        .insert("cat/sub", "c".to_string(), ParamVal::from(3))
        .unwrap();
    current
        .insert("", "e".to_string(), ParamVal::from(5))
        .unwrap();
    let mut server = CategorizedParamMap::default();
    server
        .insert("", "a".to_string(), ParamVal::Int(None))
        .unwrap();
    // type differs, server still wins
    server
        .insert("cat", "b".to_string(), ParamVal::Bool(true))
        .unwrap();
    server
        .insert("cat/sub", "d".to_string(), ParamVal::from(4))
        .unwrap();
    // category on the server replaces the parameter
    server
        .insert("e", "f".to_string(), ParamVal::from(6))
        .unwrap();
    let merged = current.merge(server);
    let mut reference = CategorizedParamMap::default();
    reference
        .insert("", "a".to_string(), ParamVal::Int(None))
        .unwrap();
    reference
        .insert("cat", "b".to_string(), ParamVal::Bool(true))
        .unwrap();
    reference
        .insert("cat/sub", "c".to_string(), ParamVal::from(3))
        .unwrap();
    reference
        .insert("cat/sub", "d".to_string(), ParamVal::from(4))
        .unwrap();
    reference
        .insert("e", "f".to_string(), ParamVal::from(6))
        .unwrap();
    assert_eq!(merged, reference);
}
