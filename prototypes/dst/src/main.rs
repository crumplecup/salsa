use std::hint::black_box;
pub trait Ingredient: Send + Sync { fn val(&self, x: u64) -> u64; }
pub trait IngredientList: Send + Sync { fn get(&self, i: usize) -> Option<&dyn Ingredient>; }
pub struct I0(pub u64);
impl Ingredient for I0 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 0 } }
pub struct I1(pub u64);
impl Ingredient for I1 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 1 } }
pub struct I2(pub u64);
impl Ingredient for I2 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 2 } }
pub struct I3(pub u64);
impl Ingredient for I3 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 3 } }
pub struct I4(pub u64);
impl Ingredient for I4 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 4 } }
pub struct I5(pub u64);
impl Ingredient for I5 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 5 } }
pub struct I6(pub u64);
impl Ingredient for I6 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 6 } }
pub struct I7(pub u64);
impl Ingredient for I7 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 7 } }
pub struct I8(pub u64);
impl Ingredient for I8 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 8 } }
pub struct I9(pub u64);
impl Ingredient for I9 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 9 } }
pub struct I10(pub u64);
impl Ingredient for I10 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 10 } }
pub struct I11(pub u64);
impl Ingredient for I11 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 11 } }
pub struct I12(pub u64);
impl Ingredient for I12 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 12 } }
pub struct I13(pub u64);
impl Ingredient for I13 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 13 } }
pub struct I14(pub u64);
impl Ingredient for I14 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 14 } }
pub struct I15(pub u64);
impl Ingredient for I15 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 15 } }
pub struct I16(pub u64);
impl Ingredient for I16 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 16 } }
pub struct I17(pub u64);
impl Ingredient for I17 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 17 } }
pub struct I18(pub u64);
impl Ingredient for I18 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 18 } }
pub struct I19(pub u64);
impl Ingredient for I19 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 19 } }
pub struct I20(pub u64);
impl Ingredient for I20 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 20 } }
pub struct I21(pub u64);
impl Ingredient for I21 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 21 } }
pub struct I22(pub u64);
impl Ingredient for I22 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 22 } }
pub struct I23(pub u64);
impl Ingredient for I23 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 23 } }
pub struct I24(pub u64);
impl Ingredient for I24 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 24 } }
pub struct I25(pub u64);
impl Ingredient for I25 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 25 } }
pub struct I26(pub u64);
impl Ingredient for I26 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 26 } }
pub struct I27(pub u64);
impl Ingredient for I27 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 27 } }
pub struct I28(pub u64);
impl Ingredient for I28 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 28 } }
pub struct I29(pub u64);
impl Ingredient for I29 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 29 } }
pub struct I30(pub u64);
impl Ingredient for I30 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 30 } }
pub struct I31(pub u64);
impl Ingredient for I31 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 31 } }
pub struct I32(pub u64);
impl Ingredient for I32 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 32 } }
pub struct I33(pub u64);
impl Ingredient for I33 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 33 } }
pub struct I34(pub u64);
impl Ingredient for I34 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 34 } }
pub struct I35(pub u64);
impl Ingredient for I35 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 35 } }
pub struct I36(pub u64);
impl Ingredient for I36 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 36 } }
pub struct I37(pub u64);
impl Ingredient for I37 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 37 } }
pub struct I38(pub u64);
impl Ingredient for I38 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 38 } }
pub struct I39(pub u64);
impl Ingredient for I39 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 39 } }
pub struct I40(pub u64);
impl Ingredient for I40 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 40 } }
pub struct I41(pub u64);
impl Ingredient for I41 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 41 } }
pub struct I42(pub u64);
impl Ingredient for I42 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 42 } }
pub struct I43(pub u64);
impl Ingredient for I43 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 43 } }
pub struct I44(pub u64);
impl Ingredient for I44 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 44 } }
pub struct I45(pub u64);
impl Ingredient for I45 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 45 } }
pub struct I46(pub u64);
impl Ingredient for I46 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 46 } }
pub struct I47(pub u64);
impl Ingredient for I47 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 47 } }
pub struct I48(pub u64);
impl Ingredient for I48 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 48 } }
pub struct I49(pub u64);
impl Ingredient for I49 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 49 } }
pub struct I50(pub u64);
impl Ingredient for I50 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 50 } }
pub struct I51(pub u64);
impl Ingredient for I51 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 51 } }
pub struct I52(pub u64);
impl Ingredient for I52 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 52 } }
pub struct I53(pub u64);
impl Ingredient for I53 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 53 } }
pub struct I54(pub u64);
impl Ingredient for I54 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 54 } }
pub struct I55(pub u64);
impl Ingredient for I55 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 55 } }
pub struct I56(pub u64);
impl Ingredient for I56 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 56 } }
pub struct I57(pub u64);
impl Ingredient for I57 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 57 } }
pub struct I58(pub u64);
impl Ingredient for I58 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 58 } }
pub struct I59(pub u64);
impl Ingredient for I59 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 59 } }
pub struct I60(pub u64);
impl Ingredient for I60 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 60 } }
pub struct I61(pub u64);
impl Ingredient for I61 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 61 } }
pub struct I62(pub u64);
impl Ingredient for I62 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 62 } }
pub struct I63(pub u64);
impl Ingredient for I63 { #[inline(never)] fn val(&self, x: u64) -> u64 { self.0.wrapping_mul(x) + 63 } }
pub struct List {
    pub f0: I0,
    pub f1: I1,
    pub f2: I2,
    pub f3: I3,
    pub f4: I4,
    pub f5: I5,
    pub f6: I6,
    pub f7: I7,
    pub f8: I8,
    pub f9: I9,
    pub f10: I10,
    pub f11: I11,
    pub f12: I12,
    pub f13: I13,
    pub f14: I14,
    pub f15: I15,
    pub f16: I16,
    pub f17: I17,
    pub f18: I18,
    pub f19: I19,
    pub f20: I20,
    pub f21: I21,
    pub f22: I22,
    pub f23: I23,
    pub f24: I24,
    pub f25: I25,
    pub f26: I26,
    pub f27: I27,
    pub f28: I28,
    pub f29: I29,
    pub f30: I30,
    pub f31: I31,
    pub f32: I32,
    pub f33: I33,
    pub f34: I34,
    pub f35: I35,
    pub f36: I36,
    pub f37: I37,
    pub f38: I38,
    pub f39: I39,
    pub f40: I40,
    pub f41: I41,
    pub f42: I42,
    pub f43: I43,
    pub f44: I44,
    pub f45: I45,
    pub f46: I46,
    pub f47: I47,
    pub f48: I48,
    pub f49: I49,
    pub f50: I50,
    pub f51: I51,
    pub f52: I52,
    pub f53: I53,
    pub f54: I54,
    pub f55: I55,
    pub f56: I56,
    pub f57: I57,
    pub f58: I58,
    pub f59: I59,
    pub f60: I60,
    pub f61: I61,
    pub f62: I62,
    pub f63: I63,
}
impl IngredientList for List {
    #[inline] fn get(&self, i: usize) -> Option<&dyn Ingredient> {
        match i {
            0 => Some(&self.f0),
            1 => Some(&self.f1),
            2 => Some(&self.f2),
            3 => Some(&self.f3),
            4 => Some(&self.f4),
            5 => Some(&self.f5),
            6 => Some(&self.f6),
            7 => Some(&self.f7),
            8 => Some(&self.f8),
            9 => Some(&self.f9),
            10 => Some(&self.f10),
            11 => Some(&self.f11),
            12 => Some(&self.f12),
            13 => Some(&self.f13),
            14 => Some(&self.f14),
            15 => Some(&self.f15),
            16 => Some(&self.f16),
            17 => Some(&self.f17),
            18 => Some(&self.f18),
            19 => Some(&self.f19),
            20 => Some(&self.f20),
            21 => Some(&self.f21),
            22 => Some(&self.f22),
            23 => Some(&self.f23),
            24 => Some(&self.f24),
            25 => Some(&self.f25),
            26 => Some(&self.f26),
            27 => Some(&self.f27),
            28 => Some(&self.f28),
            29 => Some(&self.f29),
            30 => Some(&self.f30),
            31 => Some(&self.f31),
            32 => Some(&self.f32),
            33 => Some(&self.f33),
            34 => Some(&self.f34),
            35 => Some(&self.f35),
            36 => Some(&self.f36),
            37 => Some(&self.f37),
            38 => Some(&self.f38),
            39 => Some(&self.f39),
            40 => Some(&self.f40),
            41 => Some(&self.f41),
            42 => Some(&self.f42),
            43 => Some(&self.f43),
            44 => Some(&self.f44),
            45 => Some(&self.f45),
            46 => Some(&self.f46),
            47 => Some(&self.f47),
            48 => Some(&self.f48),
            49 => Some(&self.f49),
            50 => Some(&self.f50),
            51 => Some(&self.f51),
            52 => Some(&self.f52),
            53 => Some(&self.f53),
            54 => Some(&self.f54),
            55 => Some(&self.f55),
            56 => Some(&self.f56),
            57 => Some(&self.f57),
            58 => Some(&self.f58),
            59 => Some(&self.f59),
            60 => Some(&self.f60),
            61 => Some(&self.f61),
            62 => Some(&self.f62),
            63 => Some(&self.f63),
            _ => None,
        }
    }
}

pub struct VecList(pub Vec<Box<dyn Ingredient>>);
impl IngredientList for VecList { #[inline] fn get(&self, i: usize) -> Option<&dyn Ingredient> { self.0.get(i).map(|b| &**b) } }
#[inline(never)] fn lookup_dynvec(z: &Zalsa<dyn IngredientList>, i: usize, x: u64) -> u64 { z.list.get(i).unwrap().val(x) }
// today: a vector of boxes.
pub struct ZalsaVec { pub other: u64, pub v: Vec<Box<dyn Ingredient>> }
// the typed owner, last field generic and unsized-capable.
pub struct Zalsa<L: ?Sized + IngredientList> { pub other: u64, pub list: L }

#[inline(never)] fn lookup_today(z: &ZalsaVec, i: usize, x: u64) -> u64 { z.v[i].val(x) }
#[inline(never)] fn lookup_dyn(z: &Zalsa<dyn IngredientList>, i: usize, x: u64) -> u64 { z.list.get(i).unwrap().val(x) }
#[inline(never)] fn lookup_typed(z: &Zalsa<List>, x: u64) -> u64 { z.list.f37.val(x) }
// the erased lookup that returns the reference only (no call), to isolate the lookup itself.
#[inline(never)] fn ref_today(z: &ZalsaVec, i: usize) -> &dyn Ingredient { &*z.v[i] }
#[inline(never)] fn ref_dyn(z: &Zalsa<dyn IngredientList>, i: usize) -> &dyn Ingredient { z.list.get(i).unwrap() }

fn main() {
    let which = std::env::args().nth(1).unwrap();
    let mut v: Vec<Box<dyn Ingredient>> = Vec::new();
    v.push(Box::new(I0(1)));
    v.push(Box::new(I1(2)));
    v.push(Box::new(I2(3)));
    v.push(Box::new(I3(4)));
    v.push(Box::new(I4(5)));
    v.push(Box::new(I5(6)));
    v.push(Box::new(I6(7)));
    v.push(Box::new(I7(8)));
    v.push(Box::new(I8(9)));
    v.push(Box::new(I9(10)));
    v.push(Box::new(I10(11)));
    v.push(Box::new(I11(12)));
    v.push(Box::new(I12(13)));
    v.push(Box::new(I13(14)));
    v.push(Box::new(I14(15)));
    v.push(Box::new(I15(16)));
    v.push(Box::new(I16(17)));
    v.push(Box::new(I17(18)));
    v.push(Box::new(I18(19)));
    v.push(Box::new(I19(20)));
    v.push(Box::new(I20(21)));
    v.push(Box::new(I21(22)));
    v.push(Box::new(I22(23)));
    v.push(Box::new(I23(24)));
    v.push(Box::new(I24(25)));
    v.push(Box::new(I25(26)));
    v.push(Box::new(I26(27)));
    v.push(Box::new(I27(28)));
    v.push(Box::new(I28(29)));
    v.push(Box::new(I29(30)));
    v.push(Box::new(I30(31)));
    v.push(Box::new(I31(32)));
    v.push(Box::new(I32(33)));
    v.push(Box::new(I33(34)));
    v.push(Box::new(I34(35)));
    v.push(Box::new(I35(36)));
    v.push(Box::new(I36(37)));
    v.push(Box::new(I37(38)));
    v.push(Box::new(I38(39)));
    v.push(Box::new(I39(40)));
    v.push(Box::new(I40(41)));
    v.push(Box::new(I41(42)));
    v.push(Box::new(I42(43)));
    v.push(Box::new(I43(44)));
    v.push(Box::new(I44(45)));
    v.push(Box::new(I45(46)));
    v.push(Box::new(I46(47)));
    v.push(Box::new(I47(48)));
    v.push(Box::new(I48(49)));
    v.push(Box::new(I49(50)));
    v.push(Box::new(I50(51)));
    v.push(Box::new(I51(52)));
    v.push(Box::new(I52(53)));
    v.push(Box::new(I53(54)));
    v.push(Box::new(I54(55)));
    v.push(Box::new(I55(56)));
    v.push(Box::new(I56(57)));
    v.push(Box::new(I57(58)));
    v.push(Box::new(I58(59)));
    v.push(Box::new(I59(60)));
    v.push(Box::new(I60(61)));
    v.push(Box::new(I61(62)));
    v.push(Box::new(I62(63)));
    v.push(Box::new(I63(64)));
    let mut v2: Vec<Box<dyn Ingredient>> = Vec::new();
    for i in 0..64u64 { v2.push(Box::new(I0(i + 1))); }
    let zdv = Zalsa { other: 0, list: VecList(v2) };
    let zdvd: &Zalsa<dyn IngredientList> = &zdv;
    let zv = ZalsaVec { other: 0, v };
    let zt = Zalsa { other: 0, list: List {
        f0: I0(1),
        f1: I1(2),
        f2: I2(3),
        f3: I3(4),
        f4: I4(5),
        f5: I5(6),
        f6: I6(7),
        f7: I7(8),
        f8: I8(9),
        f9: I9(10),
        f10: I10(11),
        f11: I11(12),
        f12: I12(13),
        f13: I13(14),
        f14: I14(15),
        f15: I15(16),
        f16: I16(17),
        f17: I17(18),
        f18: I18(19),
        f19: I19(20),
        f20: I20(21),
        f21: I21(22),
        f22: I22(23),
        f23: I23(24),
        f24: I24(25),
        f25: I25(26),
        f26: I26(27),
        f27: I27(28),
        f28: I28(29),
        f29: I29(30),
        f30: I30(31),
        f31: I31(32),
        f32: I32(33),
        f33: I33(34),
        f34: I34(35),
        f35: I35(36),
        f36: I36(37),
        f37: I37(38),
        f38: I38(39),
        f39: I39(40),
        f40: I40(41),
        f41: I41(42),
        f42: I42(43),
        f43: I43(44),
        f44: I44(45),
        f45: I45(46),
        f46: I46(47),
        f47: I47(48),
        f48: I48(49),
        f49: I49(50),
        f50: I50(51),
        f51: I51(52),
        f52: I52(53),
        f53: I53(54),
        f54: I54(55),
        f55: I55(56),
        f56: I56(57),
        f57: I57(58),
        f58: I58(59),
        f59: I59(60),
        f60: I60(61),
        f61: I61(62),
        f62: I62(63),
        f63: I63(64),
    } };
    let zd: &Zalsa<dyn IngredientList> = &zt;
    let mut s = 0u64;
    for r in 0..100_000u64 {
        let i = black_box((r as usize * 7) % 64);
        s = s.wrapping_add(match which.as_str() {
            "today" => lookup_today(&zv, i, r),
            "dynvec" => lookup_dynvec(zdvd, i, r),
            "dyn" => lookup_dyn(zd, i, r),
            "typed" => lookup_typed(&zt, r),
            "rtoday" => ref_today(&zv, i).val(r),
            "rdyn" => ref_dyn(zd, i).val(r),
            _ => 0,
        });
    }
    println!("{s}");
}
