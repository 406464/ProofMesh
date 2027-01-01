SET search_path TO pg_temp;
CREATE TEMP TABLE tasks (
    task_id text PRIMARY KEY, module_name text DEFAULT 'Test',
    parent_node_id text, imports text, shared_prelude text, merge_version int DEFAULT 0,
    status text DEFAULT 'ACTIVE', parent_task_id text REFERENCES tasks(task_id),
    pause_reason text, dispatch_enabled integer DEFAULT 0, catalogue_archived boolean DEFAULT false,
    tags text DEFAULT '[]', frozen_statement text DEFAULT 'P', owner_planner text DEFAULT 'owner'
);
CREATE TEMP TABLE nodes(task_id text, parent_node_id text, status text, draft_checkpoint text,
    node_id serial,version int DEFAULT 1);
CREATE TEMP TABLE task_notes(task_id text,note_id int,author_role text,author_member text,content text,authority text);
CREATE TEMP TABLE contribution_sessions(task_id text,ended_at float,compile_ms int);
CREATE TEMP TABLE task_merge_retries(task_id text);
CREATE TEMP TABLE replan_proposals(task_id text,status text);
CREATE TEMP TABLE external_verification_jobs(task_id text,pending boolean);
CREATE TEMP TABLE pm_projects(project_id text,visibility text,catalogue_archived boolean DEFAULT false);
CREATE TEMP TABLE pm_work_items(project_id text,work_id text,status text,
    spec jsonb,title text,lease_epoch int DEFAULT 0,version int DEFAULT 1,source_delivery_id text,
    catalogue_archived boolean DEFAULT false);
CREATE TEMP TABLE pm_deliveries(project_id text,work_id text);
CREATE TEMP TABLE pm_work_sources(project_id text,work_id text);
CREATE TEMP TABLE pm_project_dispatch_guards(project_id text,work_id text,active boolean);

INSERT INTO tasks(task_id,module_name,status,tags) VALUES
 ('L-1','Root','ACTIVE','[]'),
 ('task_middle','RootH01','ACTIVE','["zuochai"]'),
 ('task_done','RootH01Z01','PREFLIGHT_PASSED','["zuochai"]'),
 ('task_locked','Conjectures.PmWave.Busy','ACTIVE','[]'),
 ('task_staged','Conjectures.PmWave.Staged','ACTIVE','[]'),
 ('task_retire','Conjectures.PmWave.A','ACTIVE','[]'),
 ('task_history','Conjectures.PmWave.B','PREFLIGHT_PASSED','[]'),
 ('L-erdos-p787','Other','MERGE_FAILED','[]');
INSERT INTO nodes(task_id,status)
 SELECT task_id,CASE WHEN status='PREFLIGHT_PASSED' THEN 'VERIFIED'
 WHEN task_id='task_locked' THEN 'VERIFYING'
 WHEN task_id='task_staged' THEN 'STAGED' ELSE 'OPEN' END FROM tasks;
INSERT INTO task_notes VALUES
 ('task_done',1,'planner','owner','parent PM task: task_middle','authoritative'),
 ('task_done',2,'planner','unrelated','parent PM task: task_retire','member');
INSERT INTO contribution_sessions VALUES ('task_history',1,40);
INSERT INTO pm_projects(project_id,visibility) VALUES
 ('goldbach','public'),('research-demo-20261222','private');
INSERT INTO pm_work_items(project_id,work_id,title,status,spec)
 SELECT 'goldbach',id,'Goldbach gap '||id,st,
        jsonb_build_object('task_id',id,'catalogue_revision','r','problem','p','module_name','Test',
        'frozen_statement','P','imports','[]','points',1)
 FROM (VALUES('L-one','OPEN'),('L-two','LEASED')) AS input(id,st);
