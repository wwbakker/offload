//! The service of one machine: it takes jobs, runs as many at once as it has slots, and tells how they go.

use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::{self, File, TryLockError},
    hash::{BuildHasher, RandomState},
    io::{self, BufReader, BufWriter, Read, Write},
    mem,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    process,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    config::is_inside,
    failure::{Doing, Failure, Result},
    job::{self, Folders, Job, Surroundings},
    journal::Journal,
    keep, machine,
    machine::MachineConfig,
    network,
    places::Places,
    queue::Queue,
    runtime::Runtime,
    store::Store,
    turn,
    wire::{
        self, Content, Entry, Event, Gone, Hello, Kind, Known, Listed, Offer, Origin, Outcome, PROTOCOL,
        Reply, Request, Spec, Submitting, Summary, Welcome,
    },
};

/// What a job said is kept so long after its end.
const KEEP_JOBS: Duration = Duration::from_secs(24 * 60 * 60);
/// The most the environments may take together, in bytes, each counted whole.
const MOST_ENVIRONMENTS: u64 = 30 * 1024 * 1024 * 1024;
/// How long jobs have to end when the service does.
const LAST_WAIT: Duration = Duration::from_secs(15);
/// How often the files of a job are asked for, when they keep changing.
const ROUNDS: usize = 5;
/// What the folders are called that files come in to.
const INCOMING: &str = "incoming-";

/// Who asks something of this machine.
pub enum Caller {
    /// The service's own user, on this machine.
    Here,
    Elsewhere {
        machine: String,
        names: Vec<String>,
        is_owner: bool,
    },
}

impl Caller {
    /// The owner of the machine may do with all jobs what they like, and others with their own.
    fn may_have(&self, job: &Summary) -> bool {
        match self {
            Self::Here | Self::Elsewhere { is_owner: true, .. } => true,
            Self::Elsewhere { names, .. } => job.from.as_ref().is_some_and(|from| from.names == *names),
        }
    }

    fn from(&self) -> Option<Origin> {
        match self {
            Self::Here => None,
            Self::Elsewhere { machine, names, .. } => {
                Some(Origin { machine: machine.clone(), names: names.clone() })
            }
        }
    }
}

struct State {
    queue: Queue,
    jobs: BTreeMap<String, Arc<Job>>,
    /// What is still needed of the jobs that wait.
    specs: HashMap<String, Spec>,
    /// How many each waiting job was told go before it.
    told: HashMap<String, usize>,
    /// How many jobs are being sent, and are not in the queue yet.
    arriving: usize,
    /// When a job last ended.
    last_end: Option<Instant>,
    /// The service is ending: it takes nothing more.
    closing: bool,
}

pub struct Service {
    pub places: Places,
    store: Store,
    build: String,
    state: Mutex<State>,
}

/// Which program this is.
pub fn build_id() -> String {
    env::current_exe().map_or_else(|_| "unknown".into(), |path| build_of(&path))
}

pub fn build_of(program: &Path) -> String {
    crate::store::hash_of(program).map_or_else(|_| "unknown".into(), |hash| hash[..16].to_owned())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Run the service until it is told to end. Ends at once when there is one already.
pub fn serve(places: Places) -> Result<()> {
    let folder = || format!("{} could not be used", places.state.display());
    fs::create_dir_all(places.jobs()).doing(folder)?;
    // It has what jobs said, and the way to give this machine work.
    fs::set_permissions(&places.state, fs::Permissions::from_mode(0o700)).doing(folder)?;
    // Not emptied before it is known to be this one's.
    let mut lock =
        File::options().create(true).append(true).open(places.state.join("service.lock")).doing(folder)?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => {
            eprintln!("offload: the service runs already");
            return Ok(());
        }
        Err(TryLockError::Error(source)) => return Err(Failure::Io { what: folder(), source }),
    }
    // For a person who looks for it.
    lock.set_len(0).and_then(|()| writeln!(lock, "{}", process::id())).doing(folder)?;
    let store = Store::at(places.cache.join("files")).doing(folder)?;
    let state = State {
        queue: Queue::default(),
        jobs: BTreeMap::new(),
        specs: HashMap::new(),
        told: HashMap::new(),
        arriving: 0,
        last_end: None,
        closing: false,
    };
    let service = Arc::new(Service { store, build: build_id(), state: Mutex::new(state), places });
    service.take_over();
    service.clean();

    let socket = service.places.socket();
    let listening = || format!("{} could not be listened on", socket.display());
    // One that is there is of a service that is gone: this one has the lock.
    match fs::remove_file(&socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error).doing(listening),
        _ => (),
    }
    let listener = UnixListener::bind(&socket).doing(listening)?;
    let ending = service.clone();
    ctrlc::set_handler(move || ending.close())
        .map_err(|error| Failure::Runtime { doing: "listening for signals", said: error.to_string() })?;
    eprintln!("offload: serving with {} slots", service.slots());
    let shared = service.clone();
    thread::spawn(move || network::listen(&shared));
    for connection in listener.incoming() {
        match connection.and_then(|stream| Ok((stream.try_clone()?, stream))) {
            Ok((input, output)) => {
                let service = service.clone();
                thread::spawn(move || {
                    let mut input = BufReader::new(input);
                    let mut output = BufWriter::new(output);
                    // A caller that is gone is no problem of the service: its job goes on.
                    let _ = service.answer(&Caller::Here, &mut input, &mut output);
                });
            }
            Err(error) => {
                eprintln!("offload: a caller could not be heard: {error}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

impl State {
    fn is_idle(&self) -> bool {
        self.queue.is_idle() && self.arriving == 0
    }
}

/// Counts a job for as long as it is being sent.
struct Arriving<'a>(&'a Service);

impl<'a> Arriving<'a> {
    fn new(service: &'a Service) -> Self {
        service.state().arriving += 1;
        Self(service)
    }
}

impl Drop for Arriving<'_> {
    fn drop(&mut self) {
        self.0.state().arriving -= 1;
    }
}

impl Service {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn folders(&self, id: &str) -> Folders {
        Folders { all: self.places.jobs().join(id) }
    }

    fn slots(&self) -> usize {
        MachineConfig::read(&self.places).slots()
    }

    /// Know the jobs of the service before this one. Those that had not ended are lost.
    fn take_over(&self) {
        // Files that were only for a job, and were still coming in.
        for entry in fs::read_dir(&self.places.state).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(INCOMING) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        for entry in fs::read_dir(self.places.jobs()).into_iter().flatten().flatten() {
            if let Err(error) = self.take_over_job(&entry.path()) {
                eprintln!("{} is not known any more: {error}", entry.path().display());
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    fn take_over_job(&self, dir: &Path) -> io::Result<()> {
        let folders = Folders { all: dir.to_owned() };
        let summary: Summary = serde_json::from_slice(&fs::read(folders.summary())?)?;
        let last = last_event(&folders.journal())?;
        let job = Job::new(summary, Journal::open(folders.journal())?);
        if let Some(Event::Ended(outcome)) = last {
            job.found_ended(outcome);
        } else {
            if let Ok(runtime) = Runtime::find() {
                runtime.remove_container(&job::container_name(&job.summary.id));
            }
            job.end(Outcome::Lost);
            folders.remove_files();
        }
        self.state().jobs.insert(job.summary.id.clone(), Arc::new(job));
        Ok(())
    }

    pub fn answer(
        self: &Arc<Self>,
        caller: &Caller,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let hello: Hello = wire::receive(input)?;
        let idle = self.state().is_idle();
        wire::send(
            output,
            &Welcome { protocol: PROTOCOL, build: self.build.clone(), idle, turned_away: None },
        )?;
        if hello.protocol != PROTOCOL {
            return Ok(());
        }
        // A caller may only have wanted to know whether there is a service.
        let Ok(request) = wire::receive(input) else { return Ok(()) };
        match request {
            Request::Submit(spec) => self.submit(caller, *spec, input, output),
            Request::Follow { id } => match self.job(caller, &id) {
                Ok(job) => {
                    wire::send(output, &Reply::Ok(job.summary.clone()))?;
                    job.journal.follow(output)
                }
                Err(problem) => wire::send(output, &Reply::<Summary>::Err(problem)),
            },
            Request::Stop { id } => {
                let stopped = self.job(caller, &id).map(|job| self.stop(&job));
                wire::send(output, &stopped)
            }
            Request::List => {
                let listed: Vec<Listed> = {
                    let state = self.state();
                    let theirs = state.jobs.values().filter(|job| caller.may_have(&job.summary));
                    theirs.map(|job| job.listed()).collect()
                };
                wire::send(output, &Reply::Ok(listed))
            }
            Request::Offer { environment } => wire::send(output, &Reply::Ok(self.offer(&environment))),
            Request::Quit if !matches!(caller, Caller::Here) => {
                wire::send(output, &Reply::<()>::Err("that is for the machine itself".into()))
            }
            Request::Quit => {
                let may = {
                    let mut state = self.state();
                    state.closing |= state.is_idle();
                    state.closing
                };
                if may {
                    wire::send(output, &Reply::Ok(()))?;
                    self.close()
                }
                wire::send(output, &Reply::<()>::Err("it has jobs".into()))
            }
        }
    }

    /// Somebody else's job is not said to be there.
    fn job(&self, caller: &Caller, id: &str) -> Reply<Arc<Job>> {
        let job = self.state().jobs.get(id).cloned();
        job.filter(|job| caller.may_have(&job.summary)).ok_or_else(|| format!("there is no job {id}"))
    }

    fn offer(&self, environment: &str) -> Offer {
        let (jobs, last_end) = {
            let state = self.state();
            (state.queue.len() + state.arriving, state.last_end)
        };
        let load = machine::load();
        Offer {
            arch: machine::arch().into(),
            slots: self.slots(),
            jobs,
            load,
            is_overloaded: machine::is_overloaded(load, jobs, last_end.map(|at| at.elapsed())),
            has_environment: turn::was_built(&self.places.turns(), environment),
            problem: Runtime::find().err().map(|failure| failure.to_string()),
        }
    }

    fn submit(
        self: &Arc<Self>,
        caller: &Caller,
        mut spec: Spec,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let problem = problem_of(&spec)
            .or_else(|| (self.slots() == 0).then(|| "this machine takes no jobs: its slots are 0".into()));
        if let Some(problem) = problem {
            return wire::send(output, &Submitting::Refused(problem));
        }
        let arriving = Arriving::new(self);
        // What is only for this job is not kept with the rest, so it has a place of its own until then.
        let secrets = tempfile::Builder::new().prefix(INCOMING).tempdir_in(&self.places.state)?;
        let own = Store::at(secrets.path().to_owned())?;
        if !self.receive_files(&mut spec, &own, input, output)? {
            return wire::send(output, &Submitting::Refused("its files keep changing: try again".into()));
        }
        match self.accept(caller, &spec, &own) {
            Ok(job) => {
                let known = wire::send(output, &Submitting::Accepted { id: job.summary.id.clone() })
                    .and_then(|()| wire::receive(input));
                match known {
                    Ok(Known) => self.enter_queue(&job, spec, arriving),
                    Err(_) => self.end_unstarted(&job, Outcome::Stopped),
                }
                job.journal.follow(output)
            }
            Err(problem) => wire::send(output, &Submitting::Refused(problem)),
        }
    }

    /// Ask for the files that are not here, until all are. A file that changed since it was listed is taken as
    /// it is now. Answers whether that came to an end.
    fn receive_files(
        &self,
        spec: &mut Spec,
        own: &Store,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        for _ in 0..ROUNDS {
            let mut needed = BTreeMap::new();
            for (place, entry) in spec.entries.iter().enumerate() {
                let store = if entry.included { own } else { &self.store };
                if let Content::File { hash } = &entry.content
                    && !needed.contains_key(&(entry.included, hash.clone()))
                    && !store.has(hash)?
                {
                    needed.insert((entry.included, hash.clone()), place);
                }
            }
            if needed.is_empty() {
                return Ok(true);
            }
            let places: Vec<usize> = needed.into_values().collect();
            wire::send(output, &Submitting::Need(places.clone()))?;
            let mut gone = Vec::new();
            for place in places {
                let store = if spec.entries[place].included { own } else { &self.store };
                let mut content = Incoming { input, rest: io::Cursor::default(), ended: false, gone: false };
                let hash = store.add(&mut content)?;
                if content.gone {
                    gone.push(place);
                } else {
                    spec.entries[place].content = Content::File { hash };
                }
            }
            let mut place = 0;
            spec.entries.retain(|_| {
                place += 1;
                !gone.contains(&(place - 1))
            });
        }
        Ok(false)
    }

    /// Have a job of its own for what was asked. It is not in the queue yet.
    fn accept(&self, caller: &Caller, spec: &Spec, own: &Store) -> Reply<Arc<Job>> {
        let (id, folders) =
            self.new_folder().map_err(|error| format!("there is no place for it: {error}"))?;
        let made = self.lay_out(spec, &id, &folders, own, caller.from());
        let job = match made {
            Ok(job) => Arc::new(job),
            Err(error) => {
                let _ = fs::remove_dir_all(&folders.all);
                return Err(format!("its files could not be laid out: {error}"));
            }
        };
        let mut state = self.state();
        if state.closing {
            drop(state);
            let _ = fs::remove_dir_all(&folders.all);
            return Err("the service is ending".into());
        }
        state.jobs.insert(id, job.clone());
        Ok(job)
    }

    fn enter_queue(self: &Arc<Self>, job: &Job, spec: Spec, arriving: Arriving) {
        let taken = {
            let mut state = self.state();
            // Counted once all the time: from here on it is one of the queue.
            state.arriving -= 1;
            mem::forget(arriving);
            if !state.closing {
                state.specs.insert(job.summary.id.clone(), spec);
                state.queue.add(job.summary.id.clone());
            }
            !state.closing
        };
        if taken { self.advance() } else { self.end_unstarted(job, Outcome::Lost) }
    }

    /// End a job that is not in the queue, or not any more, and never ran.
    fn end_unstarted(&self, job: &Job, outcome: Outcome) {
        self.folders(&job.summary.id).remove_files();
        job.end(outcome);
    }

    fn new_folder(&self) -> io::Result<(String, Folders)> {
        loop {
            // Short enough to type.
            let id: String = {
                let random = RandomState::new().hash_one(process::id());
                (0..5)
                    .map(|digit| {
                        char::from(b"abcdefghijkmnpqrstuvwxyz23456789"[(random >> (5 * digit)) as usize % 32])
                    })
                    .collect()
            };
            let folders = self.folders(&id);
            match fs::create_dir(&folders.all) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                made => return made.map(|()| (id, folders)),
            }
        }
    }

    fn lay_out(
        &self,
        spec: &Spec,
        id: &str,
        folders: &Folders,
        own: &Store,
        from: Option<Origin>,
    ) -> io::Result<Job> {
        let (included, source): (Vec<&Entry>, Vec<&Entry>) =
            spec.entries.iter().partition(|entry| entry.included);
        self.store.lay_out(&source, &folders.source())?;
        own.lay_out(&included, &folders.included())?;
        let summary = Summary {
            id: id.to_owned(),
            project: spec.project.clone(),
            root: spec.root.clone(),
            command: spec.command.clone(),
            asked: now(),
            from,
        };
        fs::write(folders.summary(), serde_json::to_vec(&summary)?)?;
        Ok(Job::new(summary, Journal::create(folders.journal())?))
    }

    /// Start what may start, and tell the others how many go before them.
    fn advance(self: &Arc<Self>) {
        let slots = self.slots();
        let mut state = self.state();
        while !state.closing
            && let Some(id) = state.queue.next(slots)
        {
            state.told.remove(&id);
            if let (Some(job), Some(spec)) = (state.jobs.get(&id).cloned(), state.specs.remove(&id)) {
                let service = self.clone();
                thread::spawn(move || service.run(&job, &spec));
            }
        }
        let waiting: Vec<String> = state.queue.waiting().cloned().collect();
        for (ahead, id) in waiting.into_iter().enumerate() {
            if state.told.insert(id.clone(), ahead) != Some(ahead)
                && let Some(job) = state.jobs.get(&id)
            {
                let _ = job.journal.event(&Event::Waiting { ahead });
            }
        }
    }

    fn run(self: &Arc<Self>, job: &Job, spec: &Spec) {
        let folders = self.folders(&job.summary.id);
        let around = Surroundings { turns: &self.places.turns(), uses: &|image| self.used(image) };
        // Whatever goes wrong in one job, its slot is given up and who follows it is told.
        let outcome = catch_unwind(AssertUnwindSafe(|| job::run(job, spec, &folders, &around)))
            .unwrap_or_else(|_| Outcome::Failed { said: "offload itself failed: its log says where".into() });
        folders.remove_files();
        job.end(outcome);
        {
            let mut state = self.state();
            state.queue.end(&job.summary.id);
            state.last_end = Some(Instant::now());
        }
        self.advance();
        self.clean();
    }

    fn stop(self: &Arc<Self>, job: &Job) {
        let waited = {
            let mut state = self.state();
            let id = &job.summary.id;
            let waited = state.queue.leave(id);
            if waited {
                state.specs.remove(id);
                state.told.remove(id);
            }
            waited
        };
        if waited {
            self.end_unstarted(job, Outcome::Stopped);
            self.advance();
        } else {
            job.stopping.stop();
        }
    }

    /// Remember that an environment was used now.
    fn used(&self, image: &str) {
        let folder = self.places.cache.join("environments");
        let noted =
            fs::create_dir_all(&folder).and_then(|()| File::create(folder.join(image.replace(':', "-"))));
        if let Err(error) = noted {
            eprintln!("the use of an environment was not noted: {error}");
        }
    }

    /// Throw away what is old, or too much.
    fn clean(&self) {
        let old: Vec<String> = {
            let state = self.state();
            let is_old = |job: &Job| {
                let written = fs::metadata(job.journal.path()).and_then(|found| found.modified());
                job.has_ended() && written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEEP_JOBS))
            };
            state.jobs.values().filter(|job| is_old(job)).map(|job| job.summary.id.clone()).collect()
        };
        for id in old {
            self.state().jobs.remove(&id);
            let _ = fs::remove_dir_all(self.folders(&id).all);
        }
        if let Err(error) = self.store.clean().and_then(|()| self.clean_environments()) {
            eprintln!("what is old could not all be thrown away: {error}");
        }
    }

    fn clean_environments(&self) -> io::Result<()> {
        let folder = self.places.cache.join("environments");
        let noted: Vec<_> = fs::read_dir(folder).into_iter().flatten().flatten().collect();
        let Some(runtime) = (!noted.is_empty()).then(Runtime::find).and_then(Result::ok) else {
            return Ok(());
        };
        let mut kept = Vec::new();
        for note in noted {
            match runtime.size_of(&image_of(&note.file_name().to_string_lossy())) {
                Some(size) => {
                    kept.push(keep::Kept { name: note.path(), size, used: note.metadata()?.modified()? })
                }
                None => fs::remove_file(note.path())?,
            }
        }
        for note in keep::too_much(kept, MOST_ENVIRONMENTS, |_| true) {
            let image = image_of(&note.file_name().unwrap_or_default().to_string_lossy());
            // One that a job uses now stays, and so does its note.
            if runtime.remove_image(&image).is_ok() {
                fs::remove_file(note)?;
            }
        }
        Ok(())
    }

    /// End the service: its jobs are stopped, and what waited is lost.
    fn close(&self) -> ! {
        let jobs: Vec<Arc<Job>> = {
            let mut state = self.state();
            state.closing = true;
            let waiting: Vec<String> = state.queue.waiting().cloned().collect();
            for id in &waiting {
                state.queue.leave(id);
                if let Some(job) = state.jobs.get(id) {
                    job.end(Outcome::Lost);
                    self.folders(id).remove_files();
                }
            }
            state.jobs.values().filter(|job| !job.has_ended()).cloned().collect()
        };
        jobs.iter().for_each(|job| job.stopping.stop());
        let since = SystemTime::now();
        while jobs.iter().any(|job| !job.has_ended()) && since.elapsed().is_ok_and(|age| age < LAST_WAIT) {
            thread::sleep(Duration::from_millis(50));
        }
        let _ = fs::remove_file(self.places.socket());
        process::exit(0)
    }
}

/// An image's id, from what its note is called.
fn image_of(note: &str) -> String {
    note.replacen('-', ":", 1)
}

/// Why a job is not taken, whatever its files are. A caller is not believed on paths.
fn problem_of(spec: &Spec) -> Option<String> {
    let is_a_place = |path: &Path| is_inside(path) && path.file_name().is_some();
    let paths =
        spec.entries.iter().map(|entry| entry.path.as_path()).chain(spec.out.iter().map(|out| out.as_path()));
    if let Some(outside) = paths.into_iter().find(|path| !is_a_place(path)) {
        return Some(format!("{} is not inside the project", outside.display()));
    }
    if !is_inside(&spec.inside) {
        return Some("the command would run outside the project".into());
    }
    spec.command.is_empty().then(|| "there is no command".into())
}

/// The last event of a journal, which says how the job ended if it did.
fn last_event(journal: &Path) -> io::Result<Option<Event>> {
    let mut input = BufReader::new(File::open(journal)?);
    let mut last = None;
    // One that was cut off in the middle of a frame did not end.
    while let Ok(Some(frame)) = wire::read_frame(&mut input) {
        if frame.kind == Kind::Message {
            last = Some(wire::read_message(&frame.bytes)?);
        }
    }
    Ok(last)
}

/// One file as it comes in, to be read as if it was here.
struct Incoming<'a, R> {
    input: &'a mut R,
    rest: io::Cursor<Vec<u8>>,
    ended: bool,
    gone: bool,
}

impl<R: Read> Read for Incoming<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.rest.read(buffer)?;
            if read > 0 || self.ended || buffer.is_empty() {
                return Ok(read);
            }
            match wire::read_frame(self.input)? {
                Some(frame) if frame.kind == Kind::Chunk && frame.bytes.is_empty() => self.ended = true,
                Some(frame) if frame.kind == Kind::Chunk => self.rest = io::Cursor::new(frame.bytes),
                Some(frame) if frame.kind == Kind::Message => {
                    let Gone = wire::read_message(&frame.bytes)?;
                    self.ended = true;
                    self.gone = true;
                }
                _ => return Err(io::ErrorKind::UnexpectedEof.into()),
            }
        }
    }
}
