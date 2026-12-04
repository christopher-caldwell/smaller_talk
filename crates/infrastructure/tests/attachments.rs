use smaller_talk_application::AttachmentStorage;
use smaller_talk_infrastructure::LocalAttachments;

#[tokio::test]
async fn imported_images_have_bounded_thumbnails_and_survive_source_removal() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.png");
    image::RgbImage::from_pixel(640, 480, image::Rgb([30, 80, 220]))
        .save(&source)
        .unwrap();
    let storage = LocalAttachments::new(temp.path().join("attachments"));
    let files = storage.import(vec![source.clone()]).await.unwrap();
    std::fs::remove_file(source).unwrap();
    assert!(files[0].path.is_file());
    let preview = files[0].preview_path.as_ref().unwrap();
    let dimensions = image::image_dimensions(preview).unwrap();
    assert!(dimensions.0 <= 160 && dimensions.1 <= 120);
    storage
        .collect_unreferenced(vec![files[0].path.clone(), preview.clone()])
        .await
        .unwrap();
    assert!(preview.is_file());
    storage.collect_unreferenced(vec![]).await.unwrap();
    assert!(!preview.exists());
    assert!(!files[0].path.exists());
}

#[tokio::test]
async fn reserved_image_slots_live_in_storage_and_are_collected_when_unreferenced() {
    let temp = tempfile::tempdir().unwrap();
    let storage = LocalAttachments::new(temp.path().join("attachments"));
    let slot = storage.reserve_png().unwrap();
    assert_eq!(
        slot.path.parent(),
        Some(temp.path().join("attachments").as_path())
    );
    image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
        .save(&slot.path)
        .unwrap();
    std::fs::copy(&slot.path, &slot.preview_path).unwrap();
    let file = slot
        .into_attachment("Browser comment 1.png".into())
        .unwrap();
    assert!(file.is_image());
    assert_eq!(file.byte_len, std::fs::metadata(&file.path).unwrap().len());
    let preview = file.preview_path.clone().unwrap();
    storage
        .collect_unreferenced(vec![file.path.clone(), preview.clone()])
        .await
        .unwrap();
    assert!(file.path.is_file() && preview.is_file());
    storage.collect_unreferenced(vec![]).await.unwrap();
    assert!(!file.path.exists() && !preview.exists());
}

#[tokio::test]
async fn invalid_batch_rolls_back_copies_and_never_removes_source_files() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    std::fs::write(&source, "context").unwrap();
    let root = temp.path().join("attachments");
    let storage = LocalAttachments::new(root.clone());
    let result = storage
        .import(vec![source.clone(), temp.path().to_owned()])
        .await;
    assert!(result.unwrap_err().to_string().contains("Folders"));
    assert!(source.is_file());
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
}
