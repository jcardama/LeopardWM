fn main() {
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "LeopardWM");
    res.compile().expect("Failed to compile Windows resources");
}
