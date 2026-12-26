use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use modelcruise_app::{AppError, Job, JobFile, JobStatus, Service, ServiceOptions, Task};
use serde_json::json;
use tempfile::tempdir;

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_job(home: &Path, job: &Job, file_bytes: Option<&[u8]>) {
    let directory = home.join("jobs").join(&job.id);
    let bytes = serde_json::to_vec_pretty(job).unwrap();
    write_file(&directory.join("job.json"), &bytes);
    if let Some(bytes) = file_bytes {
        write_file(&directory.join("files").join("0"), bytes);
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn completed_job(id: &str, created_at: u64, finished_at: u64, retention_secs: u64) -> Job {
    Job {
        id: id.to_string(),
        model: "image-model".to_string(),
        task: Task::ImageGeneration,
        status: JobStatus::Completed,
        progress: 1.0,
        created_at,
        started_at: Some(created_at),
        finished_at: Some(finished_at),
        error: None,
        retention_secs,
        files: vec![JobFile {
            index: 0,
            filename: "cat.png".to_string(),
            content_type: "image/png".to_string(),
            size: 4,
            sha256: "a".repeat(64),
            url: format!("/v1/jobs/{id}/files/0"),
        }],
    }
}

#[tokio::test]
async fn job_store_lists_shows_files_prunes_and_recovers() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        ..Default::default()
    })
    .unwrap();
    assert!(service.list_jobs().unwrap().is_empty());
    assert!(matches!(
        service.show_job("missing"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.show_job("Bad"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.cancel_job("missing"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.job_subscription("missing"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.job_file("missing", 0),
        Err(AppError::NotFound(_))
    ));
    assert!(service.prune_jobs(None).unwrap().is_empty());
    assert!(matches!(
        service.prune_jobs(Some(0)),
        Err(AppError::Invalid(_))
    ));

    let now = now_secs();
    let job_a = completed_job("job-a", now, now, 3600);
    write_job(&home, &job_a, Some(b"PNG!"));
    assert_eq!(service.list_jobs().unwrap(), vec![job_a.clone()]);
    assert_eq!(service.show_job("job-a").unwrap(), job_a);
    let download = service.job_file("job-a", 0).unwrap();
    assert_eq!(download.bytes, b"PNG!");
    assert_eq!(download.file.filename, "cat.png");
    assert!(matches!(
        service.job_file("job-a", 1),
        Err(AppError::NotFound(_))
    ));
    let mut subscription = service.job_subscription("job-a").unwrap();
    assert_eq!(subscription.next().await, Some(job_a.clone()));
    assert!(subscription.next().await.is_none());
    assert_eq!(service.cancel_job("job-a").unwrap(), job_a);

    let job_b = completed_job("job-b", 0, 0, 60);
    write_job(&home, &job_b, Some(b"OLD!"));
    let mut job_c = completed_job("job-c", 0, 0, 1);
    job_c.status = JobStatus::Running;
    job_c.finished_at = None;
    write_job(&home, &job_c, None);
    let listed = service.list_jobs().unwrap();
    let ids: Vec<_> = listed.iter().map(|job| job.id.as_str()).collect();
    assert!(ids.contains(&"job-a"));
    assert!(ids.contains(&"job-c"));
    assert!(!ids.contains(&"job-b"));
    assert!(!home.join("jobs/job-b").exists());
    let cancelled = service.cancel_job("job-c").unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert!(cancelled.finished_at.is_some());

    let job_d = completed_job("job-d", 0, 0, 3600);
    write_job(&home, &job_d, Some(b"D!!"));
    let removed = service.prune_jobs(Some(1)).unwrap();
    assert_eq!(removed, vec!["job-d".to_string()]);
    assert!(!home.join("jobs/job-d").exists());
    assert!(matches!(
        service.show_job("job-d"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.job_file("job-d", 0),
        Err(AppError::NotFound(_))
    ));

    let job_e = Job {
        id: "job-e".to_string(),
        model: "image-model".to_string(),
        task: Task::VideoGeneration,
        status: JobStatus::Queued,
        progress: 0.0,
        created_at: now,
        started_at: None,
        finished_at: None,
        error: None,
        retention_secs: 3600,
        files: Vec::new(),
    };
    write_job(&home, &job_e, None);
    let reopened = Service::open(ServiceOptions {
        home: Some(home.clone()),
        ..Default::default()
    })
    .unwrap();
    let recovered = reopened.show_job("job-e").unwrap();
    assert_eq!(recovered.status, JobStatus::Failed);
    assert!(recovered.finished_at.is_some());
    assert!(
        recovered
            .error
            .as_deref()
            .unwrap()
            .contains("interrupted by server restart")
    );
    service.shutdown().await;
    reopened.shutdown().await;
}

#[tokio::test]
async fn generation_submissions_validate_model_task_and_body() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        ..Default::default()
    })
    .unwrap();
    let workflow = json!({"1": {"class_type": "Example", "inputs": {}}});
    assert!(matches!(
        service
            .submit_comfyui_generation("missing", Task::Chat, json!({"workflow": workflow}))
            .await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        service
            .submit_comfyui_generation("Bad", Task::ImageGeneration, json!({"workflow": workflow}))
            .await,
        Err(AppError::NotFound(_))
    ));
    let error = service
        .submit_comfyui_generation(
            "missing-model",
            Task::ImageGeneration,
            json!({"model": "missing-model"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("is not installed"));

    write_file(
        &home.join("models/chat-model/model.toml"),
        b"schema = 1\nname = \"chat-model\"\ndescription = \"Chat\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"comfyui\"\n\n[source]\nuri = \"file:///data/models/example.gguf\"\n",
    );
    let error = service
        .submit_comfyui_generation(
            "chat-model",
            Task::ImageGeneration,
            json!({"model": "chat-model", "workflow": workflow}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("does not support task"));

    write_file(
        &home.join("models/image-model/model.toml"),
        b"schema = 1\nname = \"image-model\"\ndescription = \"Image\"\ntasks = [\"image_generation\", \"video_generation\"]\n\n[engine]\nname = \"comfyui\"\n\n[source]\nuri = \"file:///data/models/example.gguf\"\n",
    );
    let error = service
        .submit_comfyui_generation(
            "image-model",
            Task::ImageGeneration,
            json!({"model": "image-model"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("workflow"));
    let error = service
        .submit_comfyui_generation(
            "image-model",
            Task::ImageGeneration,
            json!({"model": "image-model", "workflow": "not-an-object"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("workflow"));
    let error = service
        .submit_comfyui_generation(
            "image-model",
            Task::ImageGeneration,
            json!(["not", "an", "object"]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("JSON object"));
    let error = service
        .submit_comfyui_generation(
            "image-model",
            Task::VideoGeneration,
            json!({"model": "image-model", "workflow": workflow}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("is not installed"));
    assert!(matches!(
        service
            .submit_sdcpp_generation(
                "chat-model",
                Task::ImageGeneration,
                json!({"model": "chat-model", "prompt": "a lovely cat"})
            )
            .await,
        Err(AppError::Invalid(_))
    ));
    let error = service
        .submit_sdcpp_generation(
            "image-model",
            Task::ImageGeneration,
            json!(["not", "an", "object"]),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("JSON object"));
    let error = service
        .submit_sdcpp_generation(
            "image-model",
            Task::VideoGeneration,
            json!({"model": "image-model", "prompt": "a walking cat"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("is not installed"));
    service.shutdown().await;
}
