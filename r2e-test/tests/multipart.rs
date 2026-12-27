use r2e_test::MultipartForm;

#[test]
fn encode_single_text_field() {
    let mut form = MultipartForm::new();
    form.add_text("name", "Alice");
    let body = String::from_utf8(form.encode()).unwrap();
    assert!(body.contains("Content-Disposition: form-data; name=\"name\""));
    assert!(body.contains("Alice"));
}

#[test]
fn encode_single_file() {
    let mut form = MultipartForm::new();
    form.add_file("avatar", "photo.png", "image/png", b"PNG_DATA".to_vec());
    let body = String::from_utf8(form.encode()).unwrap();
    assert!(body.contains("name=\"avatar\"; filename=\"photo.png\""));
    assert!(body.contains("Content-Type: image/png"));
    assert!(body.contains("PNG_DATA"));
}

#[test]
fn encode_mixed_fields_and_files() {
    let mut form = MultipartForm::new();
    form.add_text("description", "Profile photo");
    form.add_file("avatar", "photo.png", "image/png", b"PNG".to_vec());
    let body = String::from_utf8(form.encode()).unwrap();
    assert!(body.contains("Profile photo"));
    assert!(body.contains("filename=\"photo.png\""));
}

#[test]
fn content_type_contains_boundary() {
    let form = MultipartForm::new();
    let ct = form.content_type();
    assert!(ct.starts_with("multipart/form-data; boundary="));
    let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
    assert!(boundary.starts_with("r2e-test-boundary-"));
}

#[test]
fn encode_empty_form() {
    let form = MultipartForm::new();
    let body = String::from_utf8(form.encode()).unwrap();
    // Should contain only the closing boundary
    assert!(body.contains("--r2e-test-boundary-"));
    assert!(body.ends_with("--\r\n"));
}

#[test]
fn encode_binary_data_preserved() {
    let binary = vec![0x00, 0xFF, 0x80, 0x01];
    let mut form = MultipartForm::new();
    form.add_file("data", "bin.dat", "application/octet-stream", binary.clone());
    let encoded = form.encode();
    // The binary bytes must appear in the encoded output
    assert!(encoded
        .windows(binary.len())
        .any(|w| w == binary.as_slice()));
}

#[test]
fn unique_boundaries() {
    let a = MultipartForm::new();
    let b = MultipartForm::new();
    assert_ne!(a.boundary(), b.boundary());
}
