-- Only the title exposed at upload is eligible. Never infer it from a private asset.
ALTER TABLE documents ADD COLUMN upload_title TEXT;
