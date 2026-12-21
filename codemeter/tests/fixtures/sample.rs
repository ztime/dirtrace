pub fn classify(x: i32, items: &[i32]) -> &'static str {
    if x > 0 && x < 10 {
        return "small";
    } else if x >= 10 {
        return "big";
    }
    for i in items {
        let mut j = *i;
        while j > 0 {
            j -= 1;
        }
    }
    match x {
        -1 => "m",
        -2 => "n",
        _ => if x < 0 { "neg" } else { "zero" },
    }
}

fn a() -> i32 { b() }
fn b() -> i32 { c() }
fn c() -> i32 { 1 }
pub fn d() -> i32 { a() }

pub struct Store;

impl Store {
    pub fn save(&self, x: i32) -> i32 { self.check(x) }
    fn check(&self, x: i32) -> i32 { x }
}

#[cfg(test)]
mod tests {
    fn ignored() { if true {} }
}
