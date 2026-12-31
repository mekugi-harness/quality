pub fn score(x: i32, y: i32) -> i32 {
    let mut sum = x * 2;
    for i in 0..y {
        if i % 3 == 0 {
            sum += i + 7;
        } else {
            sum -= i * 2;
        }
    }
    sum * 5
}
