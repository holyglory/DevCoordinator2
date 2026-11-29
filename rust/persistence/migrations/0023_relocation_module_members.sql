-- A module source is its actual working-tree root. Private common/admin
-- directories remain native proof, never substitute repository roots.
CREATE TABLE relocation_module_members (
 relocation_id TEXT NOT NULL REFERENCES repository_relocations(relocation_id),
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 module_repository_id TEXT NOT NULL REFERENCES repositories(repository_id),
 checkout_id TEXT NOT NULL,
 native_worktree_id TEXT REFERENCES worktrees(worktree_id),
 kind TEXT NOT NULL CHECK(kind IN ('canonical','external','historical')),
 module_relative_path TEXT NOT NULL,
 git_common_relative_path TEXT NOT NULL,
 private_git_relative_path TEXT NOT NULL,
 old_path TEXT NOT NULL,
 new_path TEXT,
 root_identity TEXT,
 git_identity TEXT NOT NULL,
 verified_location TEXT NOT NULL CHECK(verified_location IN ('original','moved','absent')),
 location_verified_at TEXT NOT NULL,
 checkout_revision BIGINT NOT NULL CHECK(checkout_revision>0),
 checkout_record_sha256 TEXT NOT NULL CHECK(length(checkout_record_sha256)=64),
 native_json JSONB NOT NULL,
 PRIMARY KEY(relocation_id,checkout_id),
 CHECK((kind='historical' AND root_identity IS NULL AND new_path IS NULL AND verified_location='absent')
    OR (kind<>'historical' AND root_identity IS NOT NULL AND new_path IS NOT NULL AND native_worktree_id IS NOT NULL))
);
CREATE INDEX relocation_module_members_repository
 ON relocation_module_members(module_repository_id,relocation_id);
CREATE INDEX relocation_module_members_worktree
 ON relocation_module_members(native_worktree_id,relocation_id)
 WHERE native_worktree_id IS NOT NULL;
CREATE INDEX relocation_module_members_project
 ON relocation_module_members(project_id,checkout_id,relocation_id);

-- checkout_id is a durable historical identifier, intentionally not a cache-row
-- foreign key. Later honest discovery may replace an unregistered metadata ID
-- with a newly observed native identity without rewriting the old receipt.
UPDATE meta SET value='40' WHERE key='schema_version';
