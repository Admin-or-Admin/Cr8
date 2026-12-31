// The Cr8 window. It talks to the Cr8 service over its local socket or pipe.
// Names and logs come from containers we do not trust, so they are only ever shown as plain text.
#pragma once
#include "map.h"
#include <QtNetwork>
#ifdef Q_OS_WIN
#include <qt_windows.h>
#endif

inline QString enc(const QString &s) { return QString::fromLatin1(QUrl::toPercentEncoding(s)); }

class Window : public QMainWindow {
public:
    enum Page { Containers, Reload, Images, Volumes, Networks, Devices, Clean, GitHub, Community, Offline };
    enum View { Log, Startup, Settings };

    Window() {
        setWindowTitle("Cr8");
#ifndef Q_OS_MACOS // there the program itself has one, on a white tile like all others in the Dock
        setWindowIcon(appIcon());
#endif
        setMinimumSize(820, 520);
        resize(1180, 760);
        net.setProxy(QNetworkProxy::NoProxy);
        toast = new Toast(this);

        auto *side = sidebar(); // first, because the pages write their counts into it
        pages = new QStackedWidget;
        pages->addWidget(containersPage());
        pages->addWidget(reloadPage());
        pages->addWidget(imagesPage());
        pages->addWidget(volumesPage());
        pages->addWidget(networksPage());
        pages->addWidget(devicesPage());
        pages->addWidget(cleanPage());
        pages->addWidget(gitPage());
        pages->addWidget(communityPage());
        auto *wake = new Button(Button::Primary, "play", "Start the engine");
        connect(wake, &QPushButton::clicked, this, [this] {
            toast->say("Starting the engine", Tone::Plain, 0);
            act({{"POST", "/_cr8/engine/start", {}}}, "The engine is running");
        });
        pages->addWidget(offline = new Empty("warning", "The engine is not answering", {}, wake));
        pages->setObjectName("pages");

        auto *all = new QWidget;
        auto *row = new QHBoxLayout(all);
        row->setContentsMargins(0, 0, 0, 0);
        row->setSpacing(0);
        row->addWidget(side);
        row->addWidget(pages, 1);
        setCentralWidget(all);
        shortcuts();
        dress();

        showMap(QSettings().value("mapped").toString());
        soon.setSingleShot(true);
        connect(&soon, &QTimer::timeout, this, [this] { refresh(); });
        again.setSingleShot(true);
        connect(&again, &QTimer::timeout, this, [this] { watch(); });
        connect(&usageTimer, &QTimer::timeout, this, [this] { usage(); });

        const QSettings saved;
        restoreGeometry(saved.value("window").toByteArray());
        if (const auto s = saved.value("split").toByteArray(); !s.isEmpty()) split->restoreState(s);
        go(Containers);
        watch();
    }

    ~Window() override {
        // Open dialogs go first: a field that loses the focus still asks the service about what is in it.
        qDeleteAll(findChildren<QDialog *>(Qt::FindDirectChildrenOnly));
        // Requests still running must not call back into a window that is being taken apart.
        for (auto *r : net.findChildren<QNetworkReply *>()) r->disconnect();
    }

    void go(Page p) {
        if (nav[p]->isHidden()) return;
        if (p == Volumes && page == Volumes) closeFiles();
        page = p;
        nav[p]->setChecked(true);
        if (pages->currentIndex() != Offline) pages->setCurrentIndex(p);
        if (p == Clean || p == Networks) refresh();
        if (p == Devices) askDevices();
        if (p == Reload) askReload();
        if (p == GitHub || p == Community) askGit();
    }
    void look(View v) {
        view = v;
        showDetails(true);
    }

    List *containers, *images, *volumes, *files, *junk, *repos, *networks, *ports, *names, *devices;
    Empty *gitWait; // stands there while the repositories are on their way
    QPlainTextEdit *preview;
    QPlainTextEdit *log;
    QWidget *startup, *settings;
    QPushButton *prefs = nullptr;
    using Ran = std::function<void(bool, const QByteArray &)>;
    std::function<void(const QStringList &, Ran)> runner = [this](const QStringList &args, Ran done) { run(args, done); }; // the test has its own
    // The same for what takes long: gives it an input, hears every line at once, and returns how to stop it.
    using Line = std::function<void(const QString &)>;
    std::function<std::function<void()>(const QStringList &, const QByteArray &, Line, Ran)> streamer = [this](const QStringList &args, const QByteArray &input, Line line, Ran done) { return stream(args, input, line, done); };
    std::function<QString(const QString &, const QString &, const QString &)> pickFile = [this](const QString &title, const QString &name, const QString &kinds) { return QFileDialog::getSaveFileName(this, title, QDir::home().filePath(name), kinds); };
    std::function<void(std::function<void(const QString &)>)> routes = [this](std::function<void(const QString &)> done) { askRoutes(done); }; // the test has its own
    std::function<void(const QUrl &)> openLink = [](const QUrl &link) { QDesktopServices::openUrl(link); };
    std::function<QString()> pickFolder = [this] { return QFileDialog::getExistingDirectory(this, "Choose the folder that your repositories go into", QDir::homePath()); };

protected:
    // Nothing is asked while the window is minimized, so the engine can go to sleep.
    void changeEvent(QEvent *e) override {
        QMainWindow::changeEvent(e);
        if (e->type() == QEvent::WindowStateChange && isMinimized() != asleep) {
            asleep = isMinimized();
            watch();
        }
    }
    bool event(QEvent *e) override {
        const bool done = QMainWindow::event(e);
        if (e->type() == QEvent::ApplicationPaletteChange) dress();
        return done;
    }
    void resizeEvent(QResizeEvent *e) override {
        QMainWindow::resizeEvent(e);
        toast->place();
        containers->setColumnHidden(2, width() < 1080);
        containers->setColumnHidden(4, width() < 980);
        containers->setColumnHidden(5, width() < 900);
        images->setColumnHidden(2, width() < 900);
        repos->setColumnHidden(3, width() < 1000);
    }
    void closeEvent(QCloseEvent *e) override {
        QSettings s;
        s.setValue("window", saveGeometry());
        s.setValue("split", split->saveState());
        QMainWindow::closeEvent(e);
    }

private:
    using Done = std::function<void(const QJsonDocument &)>;
    using Failed = std::function<void(const QString &, int)>;
    struct Call {
        QByteArray method;
        QString path;
        QString busy; // the container this is about
    };

    // Files are looked at every so often, and what changed is built and swapped in the background.
    // `cr8 compose watch` does the work, also after this window is closed. A card shows and changes it for one project.
    struct Card {
        QFrame *frame;
        QLabel *state, *said;
        Button *power, *open, *now, *logButton, *services;
        QDoubleSpinBox *every;
        QComboBox *page;
        QMenu *menu;
        QPlainTextEdit *log;
        QTimer *apply;
        bool touched = false, working = false; // chosen here but not in use yet, and being turned on or off
        QString failed;
    };

    QNetworkAccessManager net;
    QTimer soon, again, usageTimer, trafficTimer, deviceTimer;
    QJsonObject deviceList;
    Map *map;
    Button *mapButton;
    QString mapped; // the project whose map is there instead of the list

    // What people can tell us. Each kind has the questions of its template in .github/ISSUE_TEMPLATE.
    struct Answer {
        QString id, question;
        bool needed;
        QWidget *field;
        QString text() const {
            if (auto *c = qobject_cast<QComboBox *>(field)) return c->currentText();
            if (auto *l = qobject_cast<QLineEdit *>(field)) return l->text().trimmed();
            return static_cast<QPlainTextEdit *>(field)->toPlainText().trimmed();
        }
    };
    struct Letter {
        QString file, label;
        QLineEdit *title;
        QList<Answer> answers;
    };
    QList<Letter> letters;
    QStackedWidget *letterPages;
    Button *letterSend, *letterSeen;
    QLabel *letterHow;
    QString letterUrl;
    Toast *toast;
    QStackedWidget *pages, *views, *shelves[9]; // each page shows its list, or a word about why it is empty
    Empty *offline, *noMatch, *gitLink;
    Button *nav[9], *gitToken, *gitCancel, *gitFolder, *segments[3], *updatesButton, *allButton, *cleanButton, *newest, *detailStart, *detailStop;
    QLabel *subtitle[9], *engine, *detailName, *detailState, *found;
    QLineEdit *filters[9] = {}, *finder;
    QWidget *details, *bulk, *logTools, *gitTools;
    QSplitter *split;
    LogColors *logColors;
    ShareBar *shares;
    QAction *startAction, *stopAction, *restartAction, *deleteAction, *shellAction, *browseAction, *editAction, *reloadAction;
    QPointer<QNetworkReply> events, logStream;
    QHash<QString, QPointer<QNetworkReply>> logStreams; // for a whole project, by container
    LogMerge logMerge;
    QTimer logTimer;
    QSet<QString> logQuiet; // those that have not answered yet
    QHash<QString, QJsonObject> known; // containers by id
    QHash<QString, QString> busy;      // what is being done to a container
    QHash<QString, QVariantList> history; // recent processor use, for the little graphs
    QHash<QString, Row *> rows;
    QMap<QString, Row *> projects;
    QMap<QString, Card> cards;            // hot reload, by project
    QMap<QString, QJsonObject> reloads;
    QFileSystemWatcher reloadFiles;       // it writes there when something happens
    QTimer reloadSoon;
    QScrollArea *cardArea;
    QWidget *cardList;
    bool reloadAsked = false;
    QJsonObject git;                      // what `cr8 github status` says
    QHash<QString, QString> repoBusy;     // what is being done with a repository
    QHash<QString, std::pair<bool, QByteArray>> repoSaid; // how it went the last time, and everything it said
    QString gitCode, gitPageUrl;          // while someone signs in with the browser
    std::function<void()> gitStop;
    bool reposAsked = false;
    QJsonArray imageList, volumeList, repoList, snapshotList;
    bool snapshots = false;
    QStackedWidget *volumeViews, *fileShelf; // the list of volumes, or the files in one
    Empty *noFiles;
    QLabel *filesTitle, *filesAbout, *filesPath, *previewName, *previewAbout;
    QLineEdit *fileFilter;
    Button *filesUp;
    QWidget *previewPanel;
    QString browsed, folder;              // the open volume and the folder in it, like "a/b"
    int filesAsked = 0, previewAsked = 0; // answers to earlier questions do not count
    // Networks. What stopped containers want is only in their details, so those are asked for while someone looks.
    struct Finding {
        Tone tone;
        QString text, button;
        std::function<void()> fix;
    };
    QJsonArray networkList;
    QHash<QString, QJsonObject> stoppedDetails;
    QList<Range> local; // the ranges of this computer's Wi-Fi, VPN and so on
    QSet<QString> folded; // networks whose containers are hidden
    Button *netSegments[4], *netNew, *netClean, *testButton, *namesOff;
    QStackedWidget *netViews, *nameShelf; // names: the list, off, or nothing runs
    QLabel *namesAbout;
    QWidget *netFindings, *netResults, *tester;
    QString findingsShown;
    QLineEdit *portField;
    QLabel *portAnswer;
    QComboBox *testFrom, *testTo, *testPort;
    int testsAsked = 0;
    QString shown, os = "linux";
    bool ownEngine = false; // not Docker's, so it can do more
    QWidget *ages;
    Page page = Containers;
    View view = Log;
    bool trafficAsked = false, asleep = false, versionKnown = false;
    int usagePending = 0;

    // ---- talking to the service ----

    QNetworkReply *send(const QByteArray &method, const QString &path, const QByteArray &body = {}) {
#ifdef Q_OS_WIN
        const QString fallback = R"(\\.\pipe\cr8)";
#elif defined(Q_OS_MACOS)
        const QString fallback = QDir::home().filePath(".cr8.sock"); // `cr8` serves it as the user there
#else
        const QString fallback = "/run/cr8.sock";
#endif
        QNetworkRequest req(QUrl::fromEncoded(("local+http://docker" + path).toUtf8()));
        req.setAttribute(QNetworkRequest::FullLocalServerNameAttribute, qEnvironmentVariable("CR8_SOCKET", fallback));
        req.setHeader(QNetworkRequest::ContentTypeHeader, "application/json");
        QHttp1Configuration many; // the log and the events each hold a connection for as long as they are open
        many.setNumberOfConnectionsPerHost(100);
        req.setHttp1Configuration(many);
        auto *r = net.sendCustomRequest(req, method, body);
        connect(r, &QNetworkReply::finished, r, &QObject::deleteLater);
        return r;
    }

    // The engine puts its message in the body of a failed answer.
    static QString errorOf(QNetworkReply *r, const QByteArray &body) {
        const QString said = QJsonDocument::fromJson(body)["message"].toString();
        if (!said.isEmpty()) return said;
        if (r->attribute(QNetworkRequest::HttpStatusCodeAttribute).isValid()) return r->errorString();
#ifdef Q_OS_MACOS
        return "The Cr8 service does not answer. Start it with: cr8 ps\n" + r->errorString();
#else
        return "The Cr8 service does not answer. Install or repair it with: cr8 install\n" + r->errorString();
#endif
    }

    void call(const QByteArray &method, const QString &path, const QByteArray &body, Done done, Failed failed = {}) {
        auto *r = send(method, path, body);
        connect(r, &QNetworkReply::finished, this, [=, this] {
            const QByteArray answer = r->readAll();
            if (r->error() == QNetworkReply::NoError) done(QJsonDocument::fromJson(answer));
            else if (const QString e = errorOf(r, answer); failed) failed(e, r->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt());
            else warn(e);
        });
    }

    void get(const QString &path, Done done, Failed failed = {}) { call("GET", path, {}, done, failed); }

    // Sends all calls at once, then says how it went.
    void act(const QList<Call> &calls, const QString &success) {
        auto left = std::make_shared<qsizetype>(calls.size());
        auto errors = std::make_shared<QStringList>();
        const auto finish = [=, this](const QString &id) {
            busy.remove(id);
            if (--*left) return;
            if (errors->isEmpty()) good(success);
            else warn(errors->join('\n'));
            refresh();
        };
        for (const auto &c : calls) {
            call(c.method, c.path, {}, [=](auto &) { finish(c.busy); }, [=](const QString &e, int) { *errors << e; finish(c.busy); });
        }
    }

    void good(const QString &text) { toast->say(text, Tone::Good, 4000); }
    void warn(const QString &text) { toast->say(text, Tone::Bad, 0); }

    // `over` is the dialog that asks, if it is not the window itself.
    bool sure(const QString &title, const QString &text, const QString &button, QWidget *over = nullptr) {
        const QPointer box(new QMessageBox(QMessageBox::Warning, "Cr8", title, QMessageBox::Cancel, over ? over : this)); // goes away with that dialog
        box->setTextFormat(Qt::PlainText);
        box->setInformativeText(text);
        auto *yes = box->addButton(button, QMessageBox::DestructiveRole);
        box->setDefaultButton(QMessageBox::Cancel);
        box->exec();
        const bool is = box && box->clickedButton() == yes;
        delete box;
        return is;
    }

    // ---- live updates ----

    void watch() {
        if (events) {
            events->disconnect(this);
            events->abort();
        }
        again.stop();
        usageTimer.stop();
        if (asleep) return showLog({});
        refresh();
        showDetails();
        usageTimer.start(4000);
        events = send("GET", "/events?filters=" + enc(R"({"type":["container","image","volume","network"]})"));
        connect(events, &QNetworkReply::readyRead, this, [this] {
            static const QRegularExpression matters(R"re("Action":"(?!exec_|top|resize))re");
            if (QString::fromUtf8(events->readAll()).contains(matters)) soon.start(120);
        });
        connect(events, &QNetworkReply::finished, this, [this] { again.start(2000); });
    }

    void engineState(const QString &error) {
        if (!error.isEmpty()) {
            versionKnown = false;
            offline->text->setText(error);
            engine->setText("Not answering");
            pages->setCurrentIndex(Offline);
            return;
        }
        if (pages->currentIndex() == Offline) pages->setCurrentIndex(page);
        if (versionKnown) return;
        versionKnown = true;
        get("/version", [this](const QJsonDocument &v) {
            os = v["Os"].toString();
            get("/_cr8/status", [this](const QJsonDocument &s) { ownEngine = !s["Attached"].toBool(true); enableActions(); }, [](auto &, int) {});
            engine->setText(QString("Engine %1\n%2 containers").arg(v["Version"].toString(), os == "windows" ? "Windows" : "Linux"));
            shelf(Containers)->code->setText(os == "windows" ? "cr8 run -d -p 8222:8222 nats" : "cr8 run -d -p 8080:80 nginx");
        }, [this](auto &, int) { versionKnown = false; });
    }

    void refresh() {
        const Failed quiet = [](auto &, int) {};
        get("/containers/json?all=1", [=, this](const QJsonDocument &d) {
            engineState({});
            showContainers(d);
            askReload();
            get("/_cr8/ready", [this](const QJsonDocument &r) { showReady(r); }, quiet);
            get("/images/json", [this](const QJsonDocument &i) { imageList = i.array(); showImages(); }, quiet);
            get("/volumes", [this](const QJsonDocument &v) { volumeList = v["Volumes"].toArray(); showVolumes(); }, quiet);
            get("/networks", [this](const QJsonDocument &n) { networkList = n.array(); showNetworks(); }, quiet);
            if (page == Networks) lookAtNetworks();
            if (page == Devices) askDevices();
            // Only our own engine has these, and not on Windows.
            get("/_cr8/snapshots", [this](const QJsonDocument &s) { snapshotList = s.array(); snapshots = true; showVolumes(); }, [this](const QString &, int) { snapshots = false; });
            // Adding up sizes is slow, so only while someone looks.
            if (page == Clean) get("/_cr8/junk", [this](const QJsonDocument &j) { showJunk(j); });
        }, [this](const QString &e, int) { engineState(e); });
    }

    void usage() {
        if (page != Containers || usagePending || QApplication::activeModalWidget()) return;
        for (const auto &c : std::as_const(known)) {
            if (c["State"] != "running") continue;
            const QString id = c["Id"].toString();
            usagePending++;
            call("GET", "/containers/" + id + "/stats?stream=0", {}, [=, this](const QJsonDocument &d) {
                usagePending--;
                auto *row = rows.value(id);
                if (!row || known[id]["State"] != "running") return;
                const double cpu = cpuPercent(d.object()), memory = memoryUsed(d.object());
                auto &points = history[id];
                points << cpu;
                if (points.size() > 30) points.removeFirst();
                row->setData(4, List::Spark, points);
                row->number(4, QString::number(cpu, 'f', 1) + " %", cpu);
                row->number(5, sizeText(memory), memory);
                if (!usagePending) map->changed();
            }, [this](auto &, int) { usagePending--; });
        }
    }

    // What flows between containers, while someone looks at the map.
    void traffic() {
        if (asleep || trafficAsked || !map->isVisible() || std::none_of(known.cbegin(), known.cend(), isUp)) return;
        trafficAsked = true;
        call("GET", "/_cr8/traffic", {}, [this](const QJsonDocument &d) { trafficAsked = false; map->traffic(d.array()); }, [this](const QString &, int code) { trafficAsked = false; map->silent(code == 404 || code == 501); });
    }

    // ---- frame ----

    // The few native widgets that need help to fit in. Colours are the system's, so this runs again when they change.
    void dress() {
        const auto c = Colors::now();
        // Qt's own style, used where the desktop has none, still draws scroll bars from another age.
        const QString bars = QApplication::style()->name() != "fusion" ? QString() : QString(R"(
            QScrollBar { background: transparent; border: 0; }
            QScrollBar:vertical { width: 12px; }
            QScrollBar:horizontal { height: 12px; }
            QScrollBar::handle { background: %1; border: 3px solid %2; border-radius: 6px; }
            QScrollBar::handle:hover { background: %3; }
            QScrollBar::handle:vertical { min-height: 36px; }
            QScrollBar::handle:horizontal { min-width: 36px; }
            QScrollBar::add-line, QScrollBar::sub-line, QScrollBar::add-page, QScrollBar::sub-page { background: %2; width: 0; height: 0; }
            QDialog QScrollBar::handle { border-color: %4; }
            QDialog QScrollBar::add-page, QDialog QScrollBar::sub-page { background: %4; }
        )").arg(mix(c.text, c.surface, 0.72).name(), c.surface.name(), mix(c.text, c.surface, 0.5).name(), palette().color(QPalette::Window).name());
        setStyleSheet(bars + QString(R"(
            QLineEdit { background: %1; border: 1px solid %2; border-radius: 7px; padding: 6px 8px; selection-background-color: %3; }
            QLineEdit:focus { border-color: %3; }
            #letters QPlainTextEdit { border: 1px solid %2; border-radius: 7px; padding: 4px; }
            #letters QPlainTextEdit:focus { border-color: %3; }
            QHeaderView { background: %1; border: 0; }
            #pages, #pages QAbstractScrollArea, #pages QScrollArea > QWidget > QWidget { background: %1; }
            QSplitter::handle { background: %1; border-top: 1px solid %2; }
            #card, #tester { background: %1; border: 1px solid %2; border-radius: 10px; }
            #side { background: %4; border-right: 1px solid %2; }
        )").arg(c.surface.name(), c.line.name(), c.accent.name(), c.side.name()));
    }

    QWidget *sidebar() {
        auto *side = new QFrame;
        side->setObjectName("side");
        side->setFixedWidth(212);
        auto *l = new QVBoxLayout(side);
        l->setContentsMargins(12, 16, 12, 14);
        l->setSpacing(3);
        auto *top = new QHBoxLayout;
        auto *mark = new QLabel;
        QPixmap logo(QSize(22, 34) * 2);
        logo.fill(Qt::transparent);
        QPainter p(&logo);
        drawLogo(&p, logo.rect());
        p.end();
        logo.setDevicePixelRatio(2);
        mark->setPixmap(logo);
        top->addWidget(mark);
        top->addSpacing(6);
        top->addWidget(label("Cr8", 1.3, QFont::DemiBold), 1);
        l->addLayout(top);
        l->addSpacing(16);
        const std::pair<const char *, const char *> items[]{{"container", "Containers"}, {"bolt", "Hot reload"}, {"image", "Images"}, {"volume", "Volumes"}, {"network", "Networks"}, {"device", "Devices"}, {"clean", "Free up space"}};
        const auto entry = [&](int i, const char *glyph, const char *name) {
            nav[i] = new Button(Button::Nav, glyph, name, keyName(QKeySequence(Qt::CTRL | Qt::Key(Qt::Key_1 + i))));
            connect(nav[i], &QPushButton::clicked, this, [=, this] { go(Page(i)); });
            l->addWidget(nav[i]);
        };
        for (int i = 0; i < GitHub; i++) entry(i, items[i].first, items[i].second);
#ifdef Q_OS_WIN
        nav[Devices]->hide(); // not possible there yet
#endif
        l->addStretch();
        entry(GitHub, "github", "GitHub");
        entry(Community, "heart", "Community");
#ifndef Q_OS_LINUX
        // Also there when the engine does not start, because a missing drive is put right here.
        prefs = new Button(Button::Nav, "settings", "Settings", keyName(QKeySequence::Preferences));
        prefs->setCheckable(false);
        connect(prefs, &QPushButton::clicked, this, [this] { settingsDialog(); });
        auto *key = new QShortcut(QKeySequence::Preferences, this);
        connect(key, &QShortcut::activated, this, [this] { if (prefs->isVisible()) settingsDialog(); });
        l->addWidget(prefs);
        l->addSpacing(6);
#endif
        engine = label("Connecting", 0.92, QFont::Normal, true);
        engine->setContentsMargins(10, 0, 0, 0);
        l->addWidget(engine);
        return side;
    }

    // Title, a line about it, and what can be done here.
    QWidget *header(Page p, const QString &title, const QList<QWidget *> &tools) {
        auto *w = new QWidget;
        auto *l = new QHBoxLayout(w);
        l->setContentsMargins(20, 16, 20, 14);
        l->setSpacing(8);
        auto *words = new QVBoxLayout;
        words->setSpacing(2);
        words->addWidget(label(title, 1.6, QFont::DemiBold));
        words->addWidget(subtitle[p] = label(" ", 1, QFont::Normal, true));
        l->addLayout(words, 1);
        for (auto *t : tools) l->addWidget(t);
        return w;
    }

    QLineEdit *search(Page p, const QString &hint) {
        auto *f = filters[p] = new QLineEdit;
        f->setPlaceholderText(hint);
        f->setClearButtonEnabled(true);
        f->addAction(lineIcon("search"), QLineEdit::LeadingPosition);
        f->setFixedWidth(220);
        f->setToolTip(keyName(QKeySequence::Find));
        connect(f, &QLineEdit::textChanged, this, [this] { applyFilter(); });
        return f;
    }

    static QString keyName(const QKeySequence &k) { return k.toString(QKeySequence::NativeText); }

    Button *runButton() {
        auto *b = new Button(Button::Primary, "plus", "Run an image", keyName(QKeySequence::New));
        connect(b, &QPushButton::clicked, this, [this] { runDialog(); });
        return b;
    }

    static QWidget *stack(std::initializer_list<QWidget *> parts) {
        auto *w = new QWidget;
        auto *l = new QVBoxLayout(w);
        l->setContentsMargins(0, 0, 0, 0);
        l->setSpacing(0);
        for (auto *p : parts) l->addWidget(p, p == *(parts.end() - 1));
        return w;
    }

    QStackedWidget *shelve(Page p, QWidget *list, Empty *empty) {
        shelves[p] = new QStackedWidget;
        shelves[p]->addWidget(list);
        shelves[p]->addWidget(empty);
        return shelves[p];
    }
    Empty *shelf(Page p) { return static_cast<Empty *>(shelves[p]->widget(1)); }

    template <typename F> QAction *action(QTreeWidget *list, const char *glyph, const QString &text, F run) {
        auto *a = new QAction(lineIcon(glyph), text, this);
        connect(a, &QAction::triggered, this, run);
        list->addAction(a);
        return a;
    }

    // A button that does what an action does, and is only there when that is possible.
    Button *bound(QAction *a, Button::Kind kind, const QString &glyph, const QString &text) {
        auto *b = new Button(kind, glyph, text, text.isEmpty() ? a->text() : QString());
        connect(b, &QPushButton::clicked, a, &QAction::trigger);
        const auto follow = [=] { b->setVisible(a->isEnabled()); };
        connect(a, &QAction::changed, b, follow);
        b->setVisible(false);
        return b;
    }

    void shortcuts() {
        const auto key = [this](const QKeySequence &k, auto run) { connect(new QShortcut(k, this), &QShortcut::activated, this, run); };
        for (int i = 0; i < Offline; i++) key(QKeySequence(Qt::CTRL | Qt::Key(Qt::Key_1 + i)), [=, this] { go(Page(i)); });
        key(QKeySequence::New, [this] { runDialog(); });
        key(QKeySequence::Refresh, [this] {
            refresh();
            if (page == Volumes && !browsed.isEmpty()) openFolder(folder);
        });
        key(QKeySequence::Find, [this] {
            auto *f = page == Volumes && !browsed.isEmpty() ? fileFilter : page == Containers && details->isVisible() && view == Log && details->isAncestorOf(QApplication::focusWidget()) ? finder : filters[page];
            if (!f) return;
            f->setFocus(Qt::ShortcutFocusReason);
            f->selectAll();
        });
        key(Qt::Key_Escape, [this] {
            auto *f = qobject_cast<QLineEdit *>(QApplication::focusWidget());
            if (f && !f->text().isEmpty()) f->clear();
            else containers->clearSelection();
        });
    }

    // Fills a plain list again and keeps the selection and the place.
    template <typename F> static void fill(List *t, const QJsonArray &list, F make) {
        QSet<QString> chosen;
        for (auto *i : t->selectedItems()) chosen << static_cast<Row *>(i)->id();
        const int scroll = t->verticalScrollBar()->value();
        t->clear();
        QList<QTreeWidgetItem *> items;
        for (const auto &v : list) items << make(v.toObject());
        t->addTopLevelItems(items);
        for (auto *i : items) i->setSelected(chosen.contains(static_cast<Row *>(i)->id()));
        t->doItemsLayout();
        t->verticalScrollBar()->setValue(scroll);
    }

    void applyFilter() {
        const QString want = filters[Containers]->text().trimmed();
        for (auto *p : std::as_const(projects)) p->setHidden(true);
        int visible = 0;
        for (auto [id, row] : rows.asKeyValueRange()) {
            const QString project = row->parent() ? row->parent()->text(0) : QString();
            const bool hide = !(nameOf(known[id]) + ' ' + known[id]["Image"].toString() + ' ' + project).contains(want, Qt::CaseInsensitive);
            row->setHidden(hide);
            if (hide) continue;
            visible++;
            if (row->parent()) row->parent()->setHidden(false);
        }
        shelves[Containers]->setCurrentIndex(known.isEmpty() ? 1 : visible ? projects.contains(mapped) ? 3 : 0 : 2);
        mapButton->setVisible(shelves[Containers]->currentIndex() == 3);
        map->changed();
        noMatch->text->setText("Nothing here is called " + want + ", and no image or project is either.");
        for (auto [p, list] : {std::pair(Images, images), std::pair(Volumes, volumes), std::pair(Devices, devices), std::pair(GitHub, repos)}) {
            for (int i = 0; i < list->topLevelItemCount(); i++) list->topLevelItem(i)->setHidden(!list->topLevelItem(i)->text(0).contains(filters[p]->text().trimmed(), Qt::CaseInsensitive));
        }
        filterNetworks();
    }

    // ---- containers ----

    QWidget *containersPage() {
        containers = new List({"Name", "State", "Ready in", "Ports", "Processor", "Memory", ""});
        containers->widths({150, 80, 130, 150, 88, 88});
        containers->numbers({4, 5});
        startAction = action(containers, "play", "Start", [this] { command(chosen(false), "start"); });
        stopAction = action(containers, "stop", "Stop", [this] { command(chosen(true), "stop"); });
        restartAction = action(containers, "restart", "Restart", [this] { command(chosen(true), "restart"); });
        shellAction = action(containers, "terminal", "Open shell", [this] { openShell(chosen(true).first()["Id"].toString()); });
        editAction = action(containers, "rename", "Change…", [this] { edit((chosen(true) + chosen(false)).first()["Id"].toString()); });
        browseAction = action(containers, "globe", "Open in browser", [this] { browse(); });
        reloadAction = action(containers, "bolt", "Hot reload…", [this] { showReload(chosenProject()); });
        deleteAction = action(containers, "trash", "Delete", [this] { remove(chosen(false)); });
        deleteAction->setShortcuts({Qt::Key_Delete, Qt::Key_Backspace}); // Mac keyboards only have the second
        deleteAction->setShortcutContext(Qt::WidgetShortcut);
        containers->hit = [this](Row *row, const QString &what) {
            if (what.startsWith("link ")) {
                if (!what.contains('/')) QDesktopServices::openUrl(QUrl("http://localhost:" + what.mid(5)));
                return;
            }
            QList<QJsonObject> up, down;
            const auto sort = [&](const QString &id) { if (known.contains(id)) (isUp(known[id]) ? up : down) << known[id]; };
            sort(row->id());
            for (int i = 0; i < row->childCount(); i++) sort(static_cast<Row *>(row->child(i))->id());
            if (what == "map") showMap(row->text(0));
            else if (what == "play") command(down, "start");
            else if (what == "stop") command(up, "stop");
            else if (what == "trash") remove(down);
            else if (what == "bolt") showReload(row->text(0));
            else if (what == "terminal" && !up.isEmpty()) openShell(up.first()["Id"].toString());
        };
        connect(containers, &QTreeWidget::itemSelectionChanged, this, [this] { enableActions(); showDetails(); });

        bulk = new QWidget;
        auto *many = new QHBoxLayout(bulk);
        many->setContentsMargins(0, 0, 0, 0);
        many->addWidget(bound(startAction, Button::Plain, "play", "Start"));
        many->addWidget(bound(stopAction, Button::Plain, "stop", "Stop"));
        many->addWidget(bound(reloadAction, Button::Plain, "bolt", "Hot reload"));
        many->addWidget(bound(deleteAction, Button::Plain, "trash", "Delete"));
        bulk->hide();

        noMatch = new Empty("search", "No container matches", {});
        auto *empty = new Empty("container", "No containers yet", "Run an image here or from a terminal. Whatever you start there shows up here at once.", runButton());
        empty->code->setText("cr8 run -d -p 8080:80 nginx");
        empty->code->show();
        shelve(Containers, containers, empty)->addWidget(noMatch);
        shelves[Containers]->addWidget(map = new Map(containers, rows));
        mapButton = new Button(Button::Plain, "back", "All containers");
        mapButton->hide();
        connect(mapButton, &QPushButton::clicked, this, [this] { showMap({}); });
        updatesButton = new Button(Button::Plain, "restart", "Updates");
        updatesButton->setToolTip("Look for newer images of your containers");
        connect(updatesButton, &QPushButton::clicked, this, [this] { updatesDialog(); });
        connect(&trafficTimer, &QTimer::timeout, this, [this] { traffic(); });
        trafficTimer.start(2000);
        split = new QSplitter(Qt::Vertical);
        split->setHandleWidth(7);
        split->addWidget(shelves[Containers]);
        split->addWidget(detailsPanel());
        split->setSizes({360, 320});
        split->setStretchFactor(0, 1);
        split->setChildrenCollapsible(false);
        auto *page = stack({header(Containers, "Containers", {bulk, mapButton, updatesButton, search(Containers, "Find a container"), runButton()}), split});
        enableActions();
        return page;
    }

    // How the containers of one project are connected and what flows between them. Without a name, the list again.
    void showMap(const QString &project) {
        if (mapped != project) containers->clearSelection();
        mapped = project;
        QSettings().setValue("mapped", project);
        map->only(project);
        applyFilter();
        traffic();
    }

    // Which containers have a newer image, with a way to change over to it and back.
    void updatesDialog() {
        auto *d = new QDialog(this);
        d->setObjectName("updates");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle("Updates");
        d->resize(720, 460);
        auto *l = new QVBoxLayout(d);
        l->setContentsMargins(20, 16, 20, 16);
        l->setSpacing(12);
        l->addWidget(words("A container keeps its settings, volumes and networks when it gets a newer image. Its volumes are saved first, and if it does not run well, everything goes back by itself.", true));
        auto *all = new List({"Container", "State", ""});
        all->widths({130, 170});
        auto *shelf = new QStackedWidget;
        auto *wait = new Empty("search", "Asking the registries", "Nothing is downloaded for this.");
        shelf->addWidget(wait);
        shelf->addWidget(all);
        l->addWidget(shelf, 1);
        auto *every = new Button(Button::Primary, "down", "Update all");
        every->hide();
        auto *line = new QHBoxLayout;
        line->addStretch();
        line->addWidget(every);
        l->addLayout(line);
        connect(every, &QPushButton::clicked, d, [=, this] { d->close(); upgrade({"--all"}, "all containers that have a newer image"); });
        all->hit = [=, this](Row *row, const QString &what) {
            const QString name = row->text(0), volumes = row->data(0, Qt::UserRole).toString();
            if (what == "link Update") {
                d->close();
                upgrade({name}, name);
            } else if (what == "link Go back") {
                if (!sure("Put " + name + " back to its old image?", "What it saved inside itself since the update is lost." + (volumes.isEmpty() ? QString() : " Its volumes go back too: " + volumes + ". How they are now is saved as a snapshot first."), "Go back", d)) return;
                d->close();
                upgrade({"--undo", "-y", name}, name);
            } else if (what.startsWith("link ")) {
                if (!sure("Keep the new image of " + name + "?", "The old image and files are deleted, so you cannot go back any more. Snapshots of its volumes stay.", "Keep it", d)) return;
                d->close();
                upgrade({"--done", name}, name);
            }
        };
        runner({"upgrade", "--json"}, [=, this, d = QPointer(d)](bool ok, const QByteArray &out) {
            if (!d) return;
            const auto list = QJsonDocument::fromJson(out).array();
            if (!ok || list.isEmpty()) {
                wait->title->setText(ok ? "No containers yet" : "This did not work");
                wait->text->setText(ok ? "Containers show up here with the state of their image." : lastWords(out));
                return;
            }
            int newer = 0;
            fill(all, list, [&](const QJsonObject &c) {
                const QString state = c["State"].toString();
                const bool can = state == "newer", back = c["Before"].isObject();
                newer += can;
                auto *row = new Row({c["Name"].toString()});
                List::height(row, 60);
                QStringList volumes;
                for (const QJsonValue v : c["Before"]["Volumes"].toArray()) volumes << v.toString();
                row->setData(0, Qt::UserRole, volumes.join(", "));
                row->setData(0, List::Sub, c["Image"].toString() + (state == "unknown" ? ": " + c["Problem"].toString() : QString()));
                row->number(1, can ? "Newer image" : state == "newest" ? "Up to date" : state == "own" ? "Made here" : state == "pinned" ? "Fixed image" : "Cannot tell", can ? 0 : 1);
                row->setData(1, List::Pill, int(can ? Tone::Accent : state == "newest" ? Tone::Good : state == "unknown" ? Tone::Wait : Tone::Plain));
                if (back) row->setData(1, List::Sub, "updated " + ago(QDateTime::currentSecsSinceEpoch() - qint64(c["Before"]["At"].toDouble())));
                QStringList links;
                if (can) links << "Update";
                if (back) links << "Go back" << "Keep";
                row->setData(2, List::Links, links);
                return row;
            });
            all->sortByColumn(1, Qt::AscendingOrder);
            every->setVisible(newer > 1);
            shelf->setCurrentIndex(1);
        });
        d->open();
    }

    void upgrade(const QStringList &args, const QString &what) {
        const bool back = args[0] == "--undo", keep = args[0] == "--done";
        toast->say((back ? "Putting back " : keep ? "Tidying up " : "Updating ") + what, Tone::Plain, 0);
        runner(QStringList{"upgrade"} + args, [=, this](bool ok, const QByteArray &out) {
            if (!ok) warn(lastWords(out));
            else good(back ? what + " has its old image again" : keep ? what + " keeps the new image" : "Updated " + what);
            refresh();
        });
    }

    // The selected containers; choosing a project means all of its containers.
    QList<QJsonObject> chosen(bool running) const {
        QSet<QString> ids;
        for (auto *i : containers->selectedItems()) {
            ids << static_cast<Row *>(i)->id();
            for (int k = 0; k < i->childCount(); k++) ids << static_cast<Row *>(i->child(k))->id();
        }
        QList<QJsonObject> out;
        for (const auto &id : std::as_const(ids)) {
            if (known.contains(id) && isUp(known[id]) == running) out << known[id];
        }
        return out;
    }

    static bool isUp(const QJsonObject &c) { return QStringList{"running", "restarting", "paused"}.contains(c["State"].toString()); }

    // "web" or "3 containers"
    static QString called(const QList<QJsonObject> &list) { return list.size() == 1 ? nameOf(list.first()) : plural(list.size(), "container"); }

    void command(const QList<QJsonObject> &list, const QString &verb) {
        if (list.isEmpty()) return;
        const QString doing = verb == "start" ? "Starting" : verb == "stop" ? "Stopping" : "Restarting";
        QList<Call> calls;
        QStringList services;
        const QString project = projectOf(list.first()), said = (verb == "start" ? "Started " : verb == "stop" ? "Stopped " : "Restarted ") + called(list);
        bool same = !project.isEmpty();
        for (const auto &c : list) {
            const QString id = c["Id"].toString();
            busy[id] = doing;
            dressRow(id);
            services << c["Labels"]["com.docker.compose.service"].toString();
            same &= projectOf(c) == project;
            calls << Call{"POST", "/containers/" + id + '/' + verb, id};
        }
        // In the order of the compose file, or those that come too early crash and are held back before the next try.
        const QString file = list.first()["Labels"]["com.docker.compose.project.config_files"].toString().section(',', 0, 0);
        if (verb == "start" && same && list.size() > 1 && QFileInfo::exists(file)) {
            return compose(project, QStringList{"start"} + services, [=, this](bool ok, const QByteArray &out) {
                for (const auto &c : list) busy.remove(c["Id"].toString());
                ok ? good(said) : warn(lastWords(out));
                refresh();
            });
        }
        act(calls, said);
    }

    void remove(const QList<QJsonObject> &list) {
        if (list.isEmpty()) return;
        QList<Call> calls;
        QStringList names;
        for (const auto &c : list) names << nameOf(c), calls << Call{"DELETE", "/containers/" + c["Id"].toString(), {}};
        if (sure("Delete " + called(list) + "?", (names.size() > 1 ? names.join(", ") + "\n\n" : QString()) + "Files saved inside are lost. Volumes stay.", "Delete")) act(calls, "Deleted " + called(list));
    }

    static QList<int> webPorts(const QList<QJsonObject> &list) {
        QSet<int> ports;
        for (const auto &c : list) {
            for (const QJsonValue p : c["Ports"].toArray()) {
                if (p["Type"] == "tcp" && p["PublicPort"].toInt()) ports << p["PublicPort"].toInt();
            }
        }
        auto out = ports.values();
        std::sort(out.begin(), out.end());
        return out;
    }

    void browse() {
        const auto ports = webPorts(chosen(true));
        int port = ports.first();
        if (ports.size() > 1) {
            QMenu menu;
            for (int p : ports) menu.addAction(QString("Port %1").arg(p))->setData(p);
            auto *picked = menu.exec(QCursor::pos());
            if (!picked) return;
            port = picked->data().toInt();
        }
        QDesktopServices::openUrl(QUrl(QString("http://localhost:%1").arg(port)));
    }

    static QString program() {
        return QDir(QCoreApplication::applicationDirPath()).absoluteFilePath(
#ifdef Q_OS_WIN
            "../cr8.exe"
#elif defined(Q_OS_MACOS)
            "../../../../cr8" // out of Cr8.app/Contents/MacOS
#else
            "../cr8"
#endif
        );
    }

    void openShell(const QString &id) {
        const QString cr8 = program();
        QProcess p;
#ifdef Q_OS_WIN
        p.setProgram(cr8);
        p.setArguments({"shell", id});
        p.setCreateProcessArgumentsModifier([](QProcess::CreateProcessArguments *a) {
            a->flags |= CREATE_NEW_CONSOLE;
            a->startupInfo->dwFlags &= ~STARTF_USESTDHANDLES;
        });
        if (!p.startDetached()) warn("The shell could not open: " + p.errorString());
#elif defined(Q_OS_MACOS)
        p.setProgram("osascript");
        p.setArguments({"-e", "on run argv", "-e", "tell application \"Terminal\"", "-e", "activate", "-e", "do script (quoted form of item 1 of argv) & \" shell \" & (quoted form of item 2 of argv)", "-e", "end tell", "-e", "end run", cr8, id});
        if (!p.startDetached()) warn("The shell could not open: " + p.errorString());
#else
        const QList<QStringList> terminals{{"xdg-terminal-exec"}, {"konsole", "-e"}, {"ptyxis", "--"}, {"gnome-terminal", "--"}, {"alacritty", "-e"}, {"kitty"}, {"foot"}, {"ghostty", "-e"}, {"xfce4-terminal", "-x"}, {"xterm", "-e"}};
        QStringList names;
        for (const auto &t : terminals) {
            names << t.first();
            if (QStandardPaths::findExecutable(t.first()).isEmpty()) continue;
            p.setProgram(t.first());
            p.setArguments(t.mid(1) + QStringList{cr8, "shell", id});
            if (p.startDetached()) return;
        }
        warn("None of these terminals is installed: " + names.join(", "));
#endif
    }

    // Runs `cr8` as this user: the service may not read everyone's files.
    void run(const QStringList &args, Ran done) {
        auto *p = new QProcess(this);
        p->setProcessChannelMode(QProcess::MergedChannels);
        connect(p, &QProcess::errorOccurred, this, [=](QProcess::ProcessError e) {
            if (e != QProcess::FailedToStart) return;
            p->deleteLater();
            done(false, p->errorString().toUtf8());
        });
        connect(p, &QProcess::finished, this, [=](int code) { p->deleteLater(); done(code == 0, p->readAll()); });
#ifdef Q_OS_WIN
        p->setCreateProcessArgumentsModifier([](QProcess::CreateProcessArguments *a) { a->flags |= CREATE_NO_WINDOW; });
#endif
        p->start(program(), args);
    }

    std::function<void()> stream(const QStringList &args, const QByteArray &input, Line line, Ran done) {
        auto *p = new QProcess(this);
        auto all = std::make_shared<QByteArray>();
        auto rest = std::make_shared<QByteArray>();
        const auto read = [=] {
            const auto data = p->readAll();
            *all += data;
            *rest += data;
            // Progress is written over and over into the same line, with \r.
            rest->replace('\r', '\n');
            for (qsizetype n; (n = rest->indexOf('\n')) >= 0;) {
                const auto text = QString::fromUtf8(rest->left(n)).trimmed();
                rest->remove(0, n + 1);
                if (!text.isEmpty()) line(text);
            }
        };
        p->setProcessChannelMode(QProcess::MergedChannels);
        connect(p, &QProcess::readyRead, this, read);
        connect(p, &QProcess::errorOccurred, this, [=](QProcess::ProcessError e) {
            if (e != QProcess::FailedToStart) return;
            p->deleteLater();
            done(false, p->errorString().toUtf8());
        });
        connect(p, &QProcess::finished, this, [=](int code, QProcess::ExitStatus how) { p->deleteLater(); read(); done(code == 0 && how == QProcess::NormalExit, *all); });
#ifdef Q_OS_WIN
        p->setCreateProcessArgumentsModifier([](QProcess::CreateProcessArguments *a) { a->flags |= CREATE_NO_WINDOW; });
#endif
        p->start(program(), args);
        p->write(input);
        p->closeWriteChannel();
        return [this, p = QPointer(p)] {
            if (!p) return;
            p->disconnect(this);
            p->kill();
            p->deleteLater();
        };
    }

    void compose(const QString &project, const QStringList &args, Ran done) {
        QJsonObject labels;
        for (const auto &c : std::as_const(known)) if (projectOf(c) == project) labels = c["Labels"].toObject();
        QStringList all{"compose", "-p", project};
        const QString dir = labels["com.docker.compose.project.working_dir"].toString();
        for (const QString &f : labels["com.docker.compose.project.config_files"].toString().split(',', Qt::SkipEmptyParts)) all << "-f" << f;
        if (!dir.isEmpty()) all << "--project-directory" << dir;
        runner(all + args, done);
    }

    static QString projectOf(const QJsonObject &c) { return c["Labels"]["com.docker.compose.project"].toString(); }

    // The project that everything selected belongs to, if it is only one.
    QString chosenProject() const {
        const auto all = chosen(true) + chosen(false);
        for (const auto &c : all) if (projectOf(c) != projectOf(all.first())) return {};
        return all.isEmpty() ? QString() : projectOf(all.first());
    }

    // ---- hot reload ----

    QWidget *reloadPage() {
        const auto opener = [this] {
            auto *b = new Button(Button::Primary, "folder", "Open a project");
            connect(b, &QPushButton::clicked, this, [this] { openProject(); });
            return b;
        };
        cardList = new QWidget;
        auto *l = new QVBoxLayout(cardList);
        l->setContentsMargins(20, 0, 20, 20);
        l->setSpacing(12);
        l->addWidget(words("Save a file, and Cr8 builds the service again in the background. The old version runs until the new one is ready, and stays if the build fails. This goes on when you close the window.", true));
        l->addStretch();
        cardArea = new QScrollArea;
        cardArea->setFrameShape(QFrame::NoFrame);
        cardArea->setWidgetResizable(true);
        cardArea->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
        cardArea->setWidget(cardList);
        auto *empty = new Empty("bolt", "No projects yet", "Hot reload works with compose projects. Open the compose file of one: Cr8 builds it, starts it, and keeps it up to date while you work.", opener());
        auto *page = stack({header(Reload, "Hot reload", {opener()}), shelve(Reload, cardArea, empty)});
        shelves[Reload]->setCurrentIndex(1);
        connect(&reloadFiles, &QFileSystemWatcher::directoryChanged, this, [this] { reloadSoon.start(80); });
        reloadSoon.setSingleShot(true);
        connect(&reloadSoon, &QTimer::timeout, this, [this] { askReload(); });
        return page;
    }

    static QString reloadFolder() { return QDir::home().filePath(".cr8/watch"); }

    void openProject() {
        const QString file = QFileDialog::getOpenFileName(this, "Open a compose file", QDir::homePath(), "Compose files (*.yaml *.yml)");
        if (file.isEmpty()) return;
        const QString name = QFileInfo(file).dir().dirName();
        toast->say("Building and starting " + name + ". The first time can take a while.", Tone::Plain, 0);
        runner({"compose", "-f", file, "up", "-d", "--watch"}, [=, this](bool ok, const QByteArray &out) {
            if (ok) good("Hot reload is on for " + name);
            else warn(lastWords(out));
            refresh();
        });
    }

    // The end of what a command said, which is where the reason stands.
    static QString lastWords(const QByteArray &out) {
        const QString all = QString::fromUtf8(out).trimmed();
        const auto at = all.lastIndexOf("cr8: ");
        return at < 0 ? all.section('\n', -4) : all.mid(at + 5);
    }

    void askReload() {
        if (std::exchange(reloadAsked, true)) return reloadSoon.start(200), void();
        runner({"compose", "watch", "--status", "--all", "--format", "json"}, [this](bool ok, const QByteArray &out) {
            reloadAsked = false;
            if (reloadFiles.directories().isEmpty() && QFileInfo::exists(reloadFolder())) reloadFiles.addPath(reloadFolder());
            const auto before = std::exchange(reloads, {});
            if (ok) for (const QJsonValue v : QJsonDocument::fromJson(out).array()) reloads[v["Project"].toString()] = v.toObject();
            for (const auto &[name, now] : reloads.asKeyValueRange()) {
                const QString problem = now["Error"].toString();
                if (page != Reload && now["On"].toBool() && !problem.isEmpty() && before.contains(name) && before[name]["Error"] != now["Error"]) warn("Hot reload of " + name + ": " + problem);
            }
            showReloads();
        });
    }

    void showReloads() {
        int on = 0, bad = 0;
        for (const auto &name : cards.keys()) {
            if (!projects.contains(name)) delete cards.take(name).frame;
        }
        auto *l = static_cast<QVBoxLayout *>(cardList->layout());
        int at = 1; // below the words
        for (const auto &name : projects.keys()) {
            if (!cards.contains(name)) l->insertWidget(at, makeCard(name));
            at++;
            dressCard(name);
            nameProject(name);
            const auto now = reloads.value(name);
            on += now["On"].toBool();
            bad += now["On"].toBool() && !now["Error"].toString().isEmpty();
        }
        shelves[Reload]->setCurrentIndex(projects.isEmpty());
        nav[Reload]->setNote(bad ? "Problem" : on ? QString("%1 on").arg(on) : QString());
        subtitle[Reload]->setText(projects.isEmpty() ? " " : on ? QString("On for %1 of %2").arg(on).arg(plural(projects.size(), "project")) : "Off");
    }

    QWidget *makeCard(const QString &project) {
        auto &c = cards[project];
        c.frame = new QFrame;
        c.frame->setObjectName("card");
        c.frame->setAccessibleName(project);
        auto *all = new QVBoxLayout(c.frame);
        all->setContentsMargins(16, 12, 16, 14);
        all->setSpacing(10);

        auto *top = new QHBoxLayout;
        top->setSpacing(6);
        top->addWidget(label(project, 1.15, QFont::DemiBold));
        top->addSpacing(6);
        top->addWidget(c.state = label({}, 0.95, QFont::DemiBold));
        top->addStretch(1);
        top->addWidget(c.open = new Button(Button::Plain, "globe", "Open page", "The page that reloads itself"));
        top->addWidget(c.now = new Button(Button::Plain, "restart", "Build now", "Do not wait for the timer or for a change"));
        top->addWidget(c.power = new Button(Button::Primary, "bolt", "Turn on"));
        all->addLayout(top);

        const auto field = [](const QString &title, QWidget *w) {
            auto *l = new QVBoxLayout;
            l->setSpacing(4);
            auto *t = label(title, 0.92, QFont::Normal, true);
            t->setBuddy(w);
            l->addWidget(t);
            l->addWidget(w, 0, Qt::AlignVCenter);
            w->setMinimumHeight(34);
            w->setAccessibleName(title);
            return l;
        };
        auto *fields = new QHBoxLayout;
        fields->setSpacing(18);
        c.every = new QDoubleSpinBox;
        c.every->setRange(0.1, 86400);
        c.every->setDecimals(1);
        c.every->setSingleStep(0.5);
        c.every->setValue(1);
        c.every->setSuffix(" s");
        c.page = new QComboBox;
        c.page->setMinimumWidth(150);
        c.services = new Button(Button::Plain, "down", "All services");
        c.menu = new QMenu(c.services);
        fields->addLayout(field("Look for changes every", c.every));
        fields->addLayout(field("Reload in the browser", c.page));
        fields->addLayout(field("Services", c.services));
        fields->addStretch(1);
        all->addLayout(fields);

        auto *low = new QHBoxLayout;
        low->addWidget(c.said = words({}), 1);
        c.said->setTextFormat(Qt::PlainText);
        low->addWidget(c.logButton = new Button(Button::Ghost, "terminal", "Log"), 0, Qt::AlignTop);
        c.logButton->setCheckable(true);
        all->addLayout(low);
        c.log = new QPlainTextEdit;
        c.log->setReadOnly(true);
        c.log->setFont(QFontDatabase::systemFont(QFontDatabase::FixedFont));
        c.log->setFixedHeight(200);
        c.log->hide();
        all->addWidget(c.log);

        // While it runs, a change here counts at once. A moment later, so that not every step of the timer does.
        c.apply = new QTimer(c.frame);
        c.apply->setSingleShot(true);
        connect(c.apply, &QTimer::timeout, this, [=, this] { if (reloads.value(project)["On"].toBool()) turnOn(project); });
        connect(c.every, &QDoubleSpinBox::valueChanged, this, [=, this] { touch(project); });
        connect(c.page, &QComboBox::activated, this, [=, this] {
            auto *page = cards[project].page;
            if (page->currentData() == "other") {
                bool ok = false;
                const QString typed = QInputDialog::getText(this, "Another address", "The port your page is published at, like 3000", QLineEdit::Normal, {}, &ok).trimmed();
                if (!cards.contains(project)) return;
                selectPage(page, ok ? typed : reloads.value(project)["Page"][0].toString());
                if (!ok) return;
            }
            touch(project);
        });
        connect(c.menu, &QMenu::triggered, this, [=, this] { nameServices(project); touch(project); });
        connect(c.services, &QPushButton::clicked, c.menu, [m = c.menu, b = c.services] { m->popup(b->mapToGlobal(QPoint(0, b->height() + 2))); });
        connect(c.logButton, &QPushButton::toggled, this, [=, this](bool on) { cards[project].log->setVisible(on); showReloadLog(project); });
        connect(c.power, &QPushButton::clicked, this, [=, this] { reloads.value(project)["On"].toBool() ? turnOff(project) : turnOn(project); });
        connect(c.now, &QPushButton::clicked, this, [=, this] { compose(project, {"watch", "--now"}, [this](bool ok, const QByteArray &out) { if (!ok) warn(lastWords(out)); }); });
        connect(c.open, &QPushButton::clicked, this, [=, this] { QDesktopServices::openUrl(QUrl(reloads.value(project)["Pages"][0].toString())); });
        return c.frame;
    }

    void touch(const QString &project) {
        auto &c = cards[project];
        c.touched = true;
        c.apply->start(700);
    }

    static void selectPage(QComboBox *page, const QString &wanted) {
        if (page->findData(wanted) < 0) page->insertItem(page->count() - 1, "Port " + wanted, wanted);
        page->setCurrentIndex(page->findData(wanted));
    }

    void nameServices(const QString &project) {
        const auto some = pickedServices(project);
        cards[project].services->setText(some.isEmpty() ? "All services" : some.size() == 1 ? some.first() : plural(some.size(), "service"));
        cards[project].services->updateGeometry();
    }

    // Empty means all of them.
    QStringList pickedServices(const QString &project) const {
        QStringList out;
        const auto all = cards[project].menu->actions();
        for (auto *a : all) if (a->isChecked()) out << a->data().toString();
        return out.size() == all.size() ? QStringList() : out;
    }

    // Everything in a card that comes from the project and from `cr8 compose watch --status`.
    void dressCard(const QString &project) {
        auto &c = cards[project];
        const auto now = reloads.value(project);
        const bool on = now["On"].toBool(), busy = now["Busy"].toBool();
        const QString problem = !c.failed.isEmpty() ? c.failed : on ? now["Error"].toString() : QString();
        QList<QJsonObject> mine;
        QStringList services;
        for (const auto &k : std::as_const(known)) if (projectOf(k) == project) mine << k, services << k["Labels"]["com.docker.compose.service"].toString();
        services.removeDuplicates();
        services.sort();

        // What was chosen here stays until it is in use. Nothing changes under someone's hands either.
        QStringList have;
        for (auto *a : c.menu->actions()) have << a->data().toString(); // desktops add shortcuts to the text
        const bool fresh = !c.touched && !c.menu->isVisible() && !c.page->view()->isVisible();
        if (fresh || have != services) {
            QStringList wanted = have.isEmpty() || fresh ? QStringList() : pickedServices(project);
            if (fresh) for (const QJsonValue s : now["Services"].toArray()) wanted << s.toString();
            if (have != services) {
                c.menu->clear();
                for (const auto &s : std::as_const(services)) {
                    auto *a = c.menu->addAction(s);
                    a->setCheckable(true);
                    a->setData(s);
                }
            }
            for (auto *a : c.menu->actions()) a->setChecked(wanted.isEmpty() || wanted.contains(a->data().toString()));
            nameServices(project);
        }
        if (fresh) {
            const QSignalBlocker quiet(c.every);
            if (!now.isEmpty() && !c.every->hasFocus()) c.every->setValue(now["Every"].toDouble(1));
        }
        const auto ports = webPorts(mine);
        if (fresh || c.page->count() == 0) {
            const QSignalBlocker quiet(c.page);
            c.page->clear();
            c.page->addItem("No page", "");
            for (int p : ports) c.page->addItem(QString("Port %1").arg(p), QString::number(p));
            c.page->addItem("Another address…", "other");
            QString wanted;
            if (now["Page"].isArray()) {
                QStringList all;
                for (const QJsonValue p : now["Page"].toArray()) all << p.toString();
                wanted = all.join(", ");
            } else {
                // The first time: the first port that is not a database's or a debugger's.
                static const QSet<int> others{1433, 1521, 3306, 5432, 5672, 6379, 9092, 9229, 11211, 27017};
                for (int p : ports) if (wanted.isEmpty() && !others.contains(p)) wanted = QString::number(p);
            }
            selectPage(c.page, wanted);
        }

        const auto colors = Colors::now();
        const QString state = c.working ? "Working" : busy ? "Building" : !problem.isEmpty() ? "Problem" : on ? "On" : "Off";
        c.state->setText(state);
        c.state->setStyleSheet("color: " + (state == "Problem" ? colors.red : state == "On" ? colors.link : colors.dim).name());
        c.power->become(on ? Button::Plain : Button::Primary, on ? "stop" : "bolt", on ? "Turn off" : "Turn on");
        c.power->setEnabled(!c.working);
        c.now->setVisible(on);
        c.now->setEnabled(!busy && !c.working);
        c.open->setVisible(on && !now["Pages"][0].toString().isEmpty());
        const QString last = now["Last"].toString(), time = QLocale().toString(QDateTime::fromSecsSinceEpoch(now["At"].toInteger()).time(), QLocale::ShortFormat);
        const bool runs = std::any_of(mine.begin(), mine.end(), isUp);
        c.said->setText((!problem.isEmpty() ? problem + (on ? "\nThe old version keeps running." : "")
            : !on ? QString(runs ? "Turn it on, and saved files show up in the running containers." : "Turning it on also starts the project.")
            : last.isEmpty() ? (now["Pages"].toArray().isEmpty() ? QString("Nothing changed yet.") : "Nothing changed yet. If " + now["Pages"][0].toString() + " was open before, reload it once. From then on it does so itself.") : last + ", at " + time));
        c.said->setStyleSheet(problem.isEmpty() ? QString() : "color: " + colors.red.name());
        c.logButton->setVisible(QFileInfo::exists(QDir(reloadFolder()).filePath(project + ".log")));
        showReloadLog(project);
    }

    void showReloadLog(const QString &project) {
        auto *log = cards[project].log;
        if (log->isHidden()) return;
        QFile f(QDir(reloadFolder()).filePath(project + ".log"));
        if (!f.open(QIODevice::ReadOnly)) return;
        f.seek(qMax(0, f.size() - 65536));
        const QString text = LogReader(true).read(f.readAll());
        if (text == log->toPlainText()) return;
        log->setPlainText(text);
        log->verticalScrollBar()->setValue(log->verticalScrollBar()->maximum());
    }

    void turnOn(const QString &project) {
        auto &c = cards[project];
        c.apply->stop();
        if (c.working) return c.apply->start(700);
        QStringList args{"watch", "-d", "--every", QString::number(c.every->value(), 'f', 1) + "s"};
        // Containers that run already stay as they are.
        if (std::any_of(known.cbegin(), known.cend(), [&](const auto &k) { return projectOf(k) == project && isUp(k); })) args << "--no-up";
        for (const auto &p : c.page->currentData().toString().split(',', Qt::SkipEmptyParts)) args << "--page" << p.trimmed();
        c.touched = false;
        work(project, args + pickedServices(project));
    }
    void turnOff(const QString &project) { work(project, {"watch", "--stop"}); }

    void work(const QString &project, const QStringList &args) {
        cards[project].working = true;
        cards[project].failed.clear();
        dressCardLater(project);
        compose(project, args, [=, this](bool ok, const QByteArray &out) {
            if (!cards.contains(project)) return;
            cards[project].working = false;
            if (!ok) cards[project].failed = lastWords(out);
            askReload();
        });
    }
    // Only what says that something happens: the fields still show what was just chosen.
    void dressCardLater(const QString &project) {
        auto &c = cards[project];
        c.state->setText("Working");
        c.state->setStyleSheet("color: " + Colors::now().dim.name());
        c.power->setEnabled(false);
        c.now->setEnabled(false);
    }

    void showReload(const QString &project) {
        go(Reload);
        showReloads();
        if (!cards.contains(project)) return;
        cardArea->widget()->layout()->activate();
        cardArea->ensureWidgetVisible(cards[project].frame);
        cards[project].power->setFocus(Qt::ShortcutFocusReason);
    }

    void enableActions() {
        const auto up = chosen(true), down = chosen(false);
        startAction->setEnabled(!down.isEmpty());
        stopAction->setEnabled(!up.isEmpty());
        restartAction->setEnabled(!up.isEmpty());
        deleteAction->setEnabled(!down.isEmpty() && up.isEmpty());
        shellAction->setEnabled(up.size() == 1 && down.isEmpty() && up.first()["State"] == "running");
        browseAction->setEnabled(!webPorts(up).isEmpty());
        reloadAction->setEnabled(!chosenProject().isEmpty());
        const auto n = up.size() + down.size();
        editAction->setEnabled(ownEngine && n == 1);
        const auto items = containers->selectedItems();
        bulk->setVisible(items.size() > 1); // for one, the panel below has the same
        countContainers();
    }

    void countContainers() {
        const auto running = std::count_if(known.begin(), known.end(), [](const auto &c) { return isUp(c); });
        const auto selected = chosen(true).size() + chosen(false).size();
        nav[Containers]->setNote(known.isEmpty() ? QString() : QString("%1 / %2").arg(running).arg(known.size()));
        subtitle[Containers]->setText(selected > 1 ? QString("%1 selected").arg(selected) : known.isEmpty() ? " " : QString("%1 running, %2 stopped").arg(running).arg(known.size() - running));
    }

    static Tone toneOf(const QString &state) {
        if (state == "Running" || state == "Healthy") return Tone::Good;
        if (state == "Starting" || state == "Paused" || state == "Stopping" || state == "Restarting") return Tone::Wait;
        return state == "Stopped" ? Tone::Plain : Tone::Bad;
    }

    // Everything in a container's row that comes from the container itself.
    void dressRow(const QString &id) {
        auto *row = rows.value(id);
        if (!row) return;
        const auto c = known[id];
        const QString service = c["Labels"]["com.docker.compose.service"].toString(), doing = busy.value(id), state = doing.isEmpty() ? stateOf(c) : doing;
        const Tone tone = toneOf(state);
        row->setText(0, service.isEmpty() ? nameOf(c) : service);
        row->setData(0, List::Sub, c["Image"].toString());
        row->setData(0, List::Glyph, "container");
        row->setData(0, List::Pill, int(tone));
        row->setText(1, state);
        row->setData(1, List::Pill, int(tone));
        row->setData(1, List::Sub, doing.isEmpty() ? sinceOf(c) : QString());
        QMap<int, QString> ports;
        for (const QJsonValue p : c["Ports"].toArray()) {
            if (const int n = p["PublicPort"].toInt()) ports[n] = QString::number(n) + (p["Type"] == "udp" ? "/udp" : "");
        }
        row->setText(3, ports.values().join(", "));
        row->setData(3, List::Links, QStringList(ports.values()));
        if (!isUp(c)) {
            history.remove(id);
            for (int n : {2, 4, 5}) row->setText(n, {}), row->setData(n, Qt::UserRole + 1, {});
            row->setData(4, List::Spark, {});
        }
        row->setData(6, List::Buttons, !doing.isEmpty() ? QStringList() : isUp(c) ? QStringList{"terminal|Open shell", "stop|Stop"} : QStringList{"trash|Delete", "play|Start"});
        if (id == shown) dressDetails();
    }

    void showContainers(const QJsonDocument &d) {
        const QString before = known.value(shown)["State"].toString();
        known.clear();
        for (const QJsonValue v : d.array()) {
            const QString id = v["Id"].toString();
            known[id] = v.toObject();
            if (busy.value(id) == "Starting" && isUp(known[id])) busy.remove(id);
        }
        containers->setSortingEnabled(false); // rows must not move while they are being filled in
        for (const auto &id : rows.keys()) {
            if (!known.contains(id)) delete rows.take(id), history.remove(id);
        }
        for (const auto &c : std::as_const(known)) {
            const QString id = c["Id"].toString(), project = c["Labels"]["com.docker.compose.project"].toString();
            auto *&row = rows[id];
            if (!row) {
                if (!project.isEmpty() && !projects.contains(project)) {
                    auto *p = projects[project] = new Row(containers, {project});
                    List::height(p, 44);
                    p->setExpanded(true);
                }
                row = project.isEmpty() ? new Row(containers) : new Row(projects[project]);
                row->setData(0, Qt::UserRole, id);
                row->setTextAlignment(4, Qt::AlignRight);
                row->setTextAlignment(5, Qt::AlignRight);
                List::height(row, 60);
            }
            dressRow(id);
        }
        for (const auto &name : projects.keys()) {
            auto *p = projects[name];
            if (!p->childCount()) {
                delete projects.take(name);
                continue;
            }
            const int up = nameProject(name);
            QStringList can;
            can << "map|Map";
            if (up < p->childCount()) can << "play|Start all";
            if (up) can << "bolt|Hot reload" << "stop|Stop all";
            p->setData(6, List::Buttons, can);
        }
        containers->setSortingEnabled(true);
        QList<std::pair<QString, QString>> needs; // what the compose file says
        for (const auto &c : std::as_const(known)) {
            for (const QString &d : c["Labels"]["com.docker.compose.depends_on"].toString().split(',', Qt::SkipEmptyParts)) {
                for (const auto &o : std::as_const(known)) if (!projectOf(c).isEmpty() && projectOf(o) == projectOf(c) && o["Labels"]["com.docker.compose.service"] == d.section(':', 0, 0)) needs << std::pair(c["Id"].toString(), o["Id"].toString());
            }
        }
        map->know(needs);
        for (int i = 0; i < repos->topLevelItemCount(); i++) dressRepo(static_cast<Row *>(repos->topLevelItem(i)));
        applyFilter();
        enableActions();
        showDetails(before != known.value(shown)["State"].toString());
        static bool first = true;
        if (std::exchange(first, false)) usage();
    }

    // What stands next to a project's name. Returns how many of its containers run.
    int nameProject(const QString &name) {
        auto *p = projects[name];
        int up = 0;
        for (int i = 0; i < p->childCount(); i++) up += isUp(known[static_cast<Row *>(p->child(i))->id()]);
        const auto now = reloads.value(name);
        p->setData(0, List::Sub, QString("%1 of %2 running").arg(up).arg(p->childCount()) + (!now["On"].toBool() ? "" : now["Error"].toString().isEmpty() ? ", hot reload on" : ", hot reload has a problem"));
        return up;
    }

    void showReady(const QJsonDocument &d) {
        for (auto [id, row] : rows.asKeyValueRange()) {
            const auto ms = d[id];
            if (ms.isDouble() && known[id]["State"] == "running") row->number(2, QString::number(ms.toDouble() / 1000, 'f', 1) + " s", ms.toDouble());
            else row->setText(2, {});
        }
    }

    // ---- details of one container ----

    QWidget *detailsPanel() {
        details = new QWidget;
        auto *all = new QVBoxLayout(details);
        all->setContentsMargins(0, 0, 0, 0);
        all->setSpacing(0);

        auto *top = new QHBoxLayout;
        top->setContentsMargins(20, 8, 14, 6);
        top->setSpacing(4);
        top->addWidget(detailName = label({}, 1.15, QFont::DemiBold));
        top->addSpacing(8);
        top->addWidget(detailState = label({}, 0.95, QFont::DemiBold));
        top->addStretch(1);
        top->addWidget(detailStart = bound(startAction, Button::Plain, "play", "Start"));
        top->addWidget(detailStop = bound(stopAction, Button::Plain, "stop", "Stop"));
        top->addWidget(bound(restartAction, Button::Plain, "restart", "Restart"));
        top->addWidget(bound(shellAction, Button::Plain, "terminal", "Shell"));
        top->addWidget(bound(browseAction, Button::Plain, "globe", "Open"));
        top->addWidget(bound(editAction, Button::Plain, "rename", "Change"));
        top->addWidget(bound(reloadAction, Button::Ghost, "bolt", {}));
        top->addWidget(bound(deleteAction, Button::Ghost, "trash", {}));
        auto *close = new Button(Button::Ghost, "close", {}, "Close (Esc)");
        connect(close, &QPushButton::clicked, containers, &QTreeWidget::clearSelection);
        top->addWidget(close);
        all->addLayout(top);

        auto *bar = new QWidget;
        bar->setMinimumHeight(44);
        auto *tabs = new QHBoxLayout(bar);
        tabs->setContentsMargins(14, 2, 14, 6);
        tabs->setSpacing(2);
        const char *names[]{"Log", "Startup", "Settings"};
        for (int i = 0; i < 3; i++) {
            tabs->addWidget(segments[i] = new Button(Button::Segment, {}, names[i]));
            connect(segments[i], &QPushButton::clicked, this, [=, this] { look(View(i)); });
        }
        segments[0]->setChecked(true);
        tabs->addStretch(1);
        logTools = new QWidget;
        auto *tools = new QHBoxLayout(logTools);
        tools->setContentsMargins(0, 0, 0, 0);
        tools->addWidget(found = label({}, 0.92, QFont::Normal, true));
        finder = new QLineEdit;
        finder->setPlaceholderText("Find in log");
        finder->setClearButtonEnabled(true);
        finder->addAction(lineIcon("search"), QLineEdit::LeadingPosition);
        finder->setFixedWidth(200);
        finder->setToolTip("Enter for the next match, Shift+Enter for the one before");
        tools->addWidget(finder);
        auto *copy = new Button(Button::Ghost, "copy", {}, "Copy the log");
        connect(copy, &QPushButton::clicked, this, [this] {
            QGuiApplication::clipboard()->setText(log->toPlainText());
            good("Copied the log");
        });
        tools->addWidget(copy);
        auto *clear = new Button(Button::Ghost, "trash", {}, "Clear log…");
        connect(clear, &QPushButton::clicked, this, [this] { clearLog(); });
        tools->addWidget(clear);
        logTimer.setSingleShot(true);
        connect(&logTimer, &QTimer::timeout, this, [this] { writeMerged(); });
        tabs->addWidget(logTools);
        all->addWidget(bar);

        log = new QPlainTextEdit;
        log->setReadOnly(true);
        log->setFont(QFontDatabase::systemFont(QFontDatabase::FixedFont));
        log->setFrameShape(QFrame::NoFrame);
        log->setMaximumBlockCount(5000);
        log->document()->setDocumentMargin(12);
        log->setTextInteractionFlags(Qt::TextSelectableByMouse | Qt::TextSelectableByKeyboard);
        logColors = new LogColors(log->document());
        connect(finder, &QLineEdit::textChanged, this, [this](const QString &t) { logColors->find(t); findInLog(true, true); });
        connect(finder, &QLineEdit::returnPressed, this, [this] { findInLog(!(QGuiApplication::keyboardModifiers() & Qt::ShiftModifier), false); });
        newest = new Button(Button::Primary, "down", "Newest");
        newest->setParent(log);
        newest->hide();
        connect(newest, &QPushButton::clicked, this, [this] { log->verticalScrollBar()->setValue(log->verticalScrollBar()->maximum()); });
        const auto place = [this] {
            auto *b = log->verticalScrollBar();
            newest->adjustSize();
            newest->move(log->viewport()->width() - newest->width() - 16, log->height() - newest->height() - 14);
            newest->setVisible(b->value() < b->maximum());
        };
        connect(log->verticalScrollBar(), &QScrollBar::valueChanged, this, place);
        connect(log->verticalScrollBar(), &QScrollBar::rangeChanged, this, place);

        views = new QStackedWidget;
        views->addWidget(log);
        for (auto **w : {&startup, &settings}) {
            auto *scroll = new QScrollArea;
            scroll->setFrameShape(QFrame::NoFrame);
            scroll->setWidgetResizable(true);
            scroll->setBackgroundRole(QPalette::Base);
            *w = scroll;
            views->addWidget(scroll);
        }
        all->addWidget(views, 1);
        details->hide();
        return details;
    }

    void findInLog(bool forward, bool fresh) {
        const QString want = finder->text();
        const auto count = want.isEmpty() ? 0 : log->toPlainText().count(want, Qt::CaseInsensitive);
        found->setText(want.isEmpty() ? QString() : count ? QString("%1 match%2").arg(count).arg(count == 1 ? "" : "es") : "No match");
        if (!count) return;
        if (fresh) log->moveCursor(QTextCursor::End); // the newest match is the likely one
        const QTextDocument::FindFlags way = forward && !fresh ? QTextDocument::FindFlags() : QTextDocument::FindBackward;
        if (log->find(want, way)) return;
        log->moveCursor(way ? QTextCursor::End : QTextCursor::Start);
        log->find(want, way);
    }

    void dressDetails() {
        const auto c = known.value(shown);
        const QString state = busy.value(shown, stateOf(c)), since = sinceOf(c);
        detailName->setText(nameOf(c));
        detailState->setText(state);
        detailState->setStyleSheet("color: " + Colors::now().of(toneOf(state)).name());
        detailState->setToolTip(since.toHtmlEscaped());
    }

    void showDetails(bool reload = false) {
        const auto items = containers->selectedItems();
        QString id = items.size() == 1 ? static_cast<Row *>(items.first())->id() : QString();
        const QString project = items.size() == 1 && items.first()->childCount() ? items.first()->text(0) : QString();
        if (!project.isEmpty()) id = "project " + project;
        else if (!known.contains(id)) id.clear();
        if (id == shown && !reload && !project.isEmpty()) return followProject();
        if (id == shown && !reload && (logStream || id.isEmpty() || view != Log)) return;
        if (id == shown && !reload && !isUp(known[id])) return; // a stopped container's log has ended
        if (id != shown) finder->clear();
        shown = id;
        details->setVisible(!id.isEmpty());
        // A project only has a log: the ones of its containers together.
        const View now = project.isEmpty() ? view : Log;
        for (int i : {Startup, Settings}) segments[i]->setVisible(project.isEmpty());
        segments[now]->setChecked(true);
        views->setCurrentIndex(now);
        logTools->setVisible(now == Log);
        showLog(now == Log && project.isEmpty() ? id : QString());
        if (id.isEmpty()) return;
        if (!project.isEmpty()) {
            log->setPlaceholderText("These containers have not written anything yet.");
            return followProject();
        }
        dressDetails();
        containers->scrollToItem(rows[id]);
        const auto place = [=, this](QWidget *where, QWidget *what) {
            if (id == shown) static_cast<QScrollArea *>(where)->setWidget(what);
            else delete what;
        };
        if (view == Startup) {
            place(startup, note("Looking at the last start"));
            get("/_cr8/why?id=" + id, [=, this](const QJsonDocument &d) { place(startup, startReport(d)); }, [=, this](const QString &e, int) { place(startup, note(e)); });
        } else if (view == Settings) {
            get("/containers/" + id + "/json", [=, this](const QJsonDocument &d) { place(settings, settingsReport(d)); }, [=, this](const QString &e, int) { place(settings, note(e)); });
        }
    }

    // The containers the open log is about: one, or all of a project.
    QList<QJsonObject> shownContainers() const {
        QList<QJsonObject> out;
        for (const auto &c : std::as_const(known)) if (c["Id"] == shown || (!projectOf(c).isEmpty() && "project " + projectOf(c) == shown)) out << c;
        return out;
    }

    void closeLog() {
        for (const auto &r : QList<QPointer<QNetworkReply>>{logStream} + logStreams.values()) {
            if (!r) continue;
            r->disconnect(this);
            r->abort();
        }
        logStream = nullptr;
        logStreams.clear();
        logMerge.clear();
        logQuiet.clear();
        logColors->names = 0;
        logTimer.stop();
        log->clear();
    }

    void addToLog(const std::function<void(QTextCursor &)> &write) {
        auto *bar = log->verticalScrollBar();
        const bool atEnd = bar->value() == bar->maximum();
        QTextCursor end(log->document());
        end.movePosition(QTextCursor::End);
        end.beginEditBlock();
        write(end);
        end.endEditBlock();
        if (atEnd) bar->setValue(bar->maximum());
    }

    // Reads the logs of the containers that are not read yet: at first all of them, later those that came or started again.
    void followProject() {
        const auto list = shownContainers();
        if (list.isEmpty() || asleep) return;
        const auto up = std::count_if(list.begin(), list.end(), [](const auto &c) { return isUp(c); });
        detailName->setText(projectOf(list.first()));
        detailState->setText(QString("%1 of %2 running").arg(up).arg(list.size()));
        detailState->setStyleSheet("color: " + Colors::now().of(!up ? Tone::Plain : up == list.size() ? Tone::Good : Tone::Wait).name());
        detailState->setToolTip({});
        for (const auto &c : list) {
            const QString id = c["Id"].toString();
            if (logStreams.contains(id) && (logStreams[id] || !isUp(c))) continue;
            const QString last = logMerge.last(id);
            logMerge.again(id);
            // Whole seconds are enough: the lines that were already there are left out.
            const QString from = last.isEmpty() ? "tail=500" : "since=" + QString::number(QDateTime::fromString(last.first(19) + 'Z', Qt::ISODate).toSecsSinceEpoch());
            auto *r = send("GET", "/containers/" + id + "/logs?stdout=1&stderr=1&follow=1&timestamps=1&" + from);
            logStreams[id] = r;
            auto reader = std::make_shared<std::optional<LogReader>>();
            const auto read = [=, this] {
                // Without a terminal, the engine marks which output a line came from.
                if (!*reader) reader->emplace(!r->header(QNetworkRequest::ContentTypeHeader).toString().contains("multiplexed"));
                logMerge.add(id, (*reader)->read(r->readAll()));
                if (!logTimer.isActive()) logTimer.start(150);
            };
            connect(r, &QNetworkReply::readyRead, this, read);
            // Older lines of one that answers late would end up below newer ones, so the first time all are waited for.
            logQuiet << id;
            logTimer.start(1500);
            const auto answered = [=, this] { if (logQuiet.remove(id) && logQuiet.isEmpty()) logTimer.start(150); };
            connect(r, &QNetworkReply::metaDataChanged, this, answered);
            connect(r, &QNetworkReply::finished, this, answered);
        }
    }

    // Lines are collected for a moment, so those of different containers can be put in order.
    void writeMerged() {
        QHash<QString, std::pair<QString, QColor>> names;
        qsizetype wide = 0;
        QMap<QString, QString> sorted; // so every container keeps its colour
        for (const auto &c : shownContainers()) {
            const QString service = c["Labels"]["com.docker.compose.service"].toString(), number = c["Labels"]["com.docker.compose.container-number"].toString();
            const QString name = service.isEmpty() ? nameOf(c) : number.isEmpty() || number == "1" ? service : service + ' ' + number;
            sorted[name + c["Id"].toString()] = c["Id"].toString();
            names[c["Id"].toString()].first = name;
            wide = qMax(wide, name.size());
        }
        const bool dark = Colors::now().surface.lightness() < 128;
        int n = 0;
        for (const auto &id : std::as_const(sorted)) names[id].second = QColor::fromHsv((200 + 67 * n++) % 360, dark ? 110 : 220, dark ? 235 : 140);
        const auto lines = logMerge.take();
        logColors->names = int(wide) + 2;
        addToLog([&](QTextCursor &to) {
            for (const auto &l : lines) {
                const auto [name, color] = names.value(l.from);
                QTextCharFormat colored;
                colored.setForeground(color);
                to.insertText(name.leftJustified(wide + 2), colored);
                to.insertText(l.text + '\n', QTextCharFormat());
            }
        });
    }

    void clearLog() {
        const auto list = shownContainers();
        if (list.isEmpty()) return;
        const QString who = shown.startsWith("project ") ? "all containers of " + projectOf(list.first()) : nameOf(list.first());
        if (!sure("Clear the log?", "What " + who + (shown.startsWith("project ") ? " have" : " has") + " written so far is deleted for good. New lines appear as usual.", "Clear log")) return;
        QList<Call> calls;
        for (const auto &c : list) calls << Call{"DELETE", "/containers/" + c["Id"].toString() + "/logs", {}};
        act(calls, "Cleared the log");
        log->clear();
    }

    void showLog(const QString &id) {
        closeLog();
        if (id.isEmpty()) return;
        log->setPlaceholderText("This container has not written anything yet.");
        get("/containers/" + id + "/json", [=, this](const QJsonDocument &d) {
            if (id != shown || logStream || asleep || view != Log) return;
            auto reader = std::make_shared<LogReader>(d["Config"]["Tty"].toBool());
            logStream = send("GET", "/containers/" + id + "/logs?stdout=1&stderr=1&follow=1&tail=1000");
            connect(logStream, &QNetworkReply::readyRead, this, [=, this] {
                const QString more = reader->read(logStream->readAll());
                addToLog([&](QTextCursor &to) { to.insertText(more); });
            });
        }, [this](const QString &e, int) { log->setPlaceholderText(e); });
    }

    // A page of rows inside the details.
    static std::pair<QWidget *, QVBoxLayout *> sheet() {
        auto *w = new QWidget;
        auto *l = new QVBoxLayout(w);
        l->setContentsMargins(20, 10, 20, 20);
        l->setSpacing(6);
        return {w, l};
    }
    static QLabel *words(const QString &text, bool dim = false) {
        auto *l = label(text, 1, QFont::Normal, dim);
        l->setWordWrap(true);
        l->setTextInteractionFlags(Qt::TextSelectableByMouse);
        return l;
    }
    static QWidget *note(const QString &text) {
        auto [w, l] = sheet();
        l->addWidget(words(text, true));
        l->addStretch();
        return w;
    }

    static QWidget *startReport(const QJsonDocument &d) {
        auto [w, l] = sheet();
        double longest = 1;
        for (const char *k : {"phases", "gaps"}) {
            for (const QJsonValue v : d[k].toArray()) longest = qMax(longest, v[0].toDouble());
        }
        const auto time = [&, l = l](double ms, const QString &text) {
            auto *row = new QHBoxLayout;
            auto *much = label(QString::number(ms / 1000, 'f', 2) + " s", 1, QFont::DemiBold);
            much->setFixedWidth(76);
            row->addWidget(much, 0, Qt::AlignTop);
            row->addWidget(words(text), 1);
            l->addLayout(row);
            l->addWidget(new Meter(ms / longest, ms > 10000 ? Tone::Bad : ms > 3000 ? Tone::Wait : Tone::Good));
            l->addSpacing(8);
        };
        const auto heading = [l = l](const QString &t) { l->addSpacing(4), l->addWidget(label(t, 1.08, QFont::DemiBold)); };
        // Advice first: it is what people came for.
        heading("What to change");
        const auto advice = d["findings"].toArray();
        if (advice.isEmpty()) l->addWidget(words("No setting is slowing this container down. Any time left is the program itself.", true));
        for (const QJsonValue f : advice) l->addWidget(words(f.toString()));
        l->addSpacing(8);
        heading("Where the time went");
        for (const QJsonValue p : d["phases"].toArray()) time(p[0].toDouble(), p[1].toString().replace(0, 1, p[1].toString().left(1).toUpper()));
        const auto gaps = d["gaps"].toArray();
        if (!gaps.isEmpty()) heading("Longest waits inside the container");
        for (const QJsonValue g : gaps) time(g[0].toDouble(), "After: " + g[1].toString() + "\nBefore: " + g[2].toString());
        l->addStretch();
        return w;
    }

    static QWidget *settingsReport(const QJsonDocument &d) {
        auto *w = new QWidget;
        auto *grid = new QGridLayout(w);
        grid->setContentsMargins(20, 10, 20, 20);
        grid->setHorizontalSpacing(24);
        grid->setVerticalSpacing(12);
        grid->setColumnStretch(1, 1);
        int row = 0;
        const auto add = [&](const QString &name, const QStringList &values) {
            grid->addWidget(label(name, 1, QFont::Normal, true), row, 0, Qt::AlignTop);
            grid->addWidget(words(values.isEmpty() ? "none" : values.join('\n'), values.isEmpty()), row++, 1);
        };
        const auto strings = [](const QJsonValue &v) { return v.toVariant().toStringList(); };
        QStringList folders, ports;
        for (const QJsonValue m : d["Mounts"].toArray()) folders << (m["Name"].toString().isEmpty() ? m["Source"] : m["Name"]).toString() + "  →  " + m["Destination"].toString();
        const auto bindings = d["HostConfig"]["PortBindings"].toObject();
        for (auto it = bindings.begin(); it != bindings.end(); ++it) {
            for (const QJsonValue b : it.value().toArray()) ports << (b["HostIp"].toString() == "127.0.0.1" ? "this computer only" : "every network") + QString(", %1  →  %2").arg(b["HostPort"].toString(), it.key());
        }
        const QString restart = d["HostConfig"]["RestartPolicy"]["Name"].toString();
        add("Image", {d["Config"]["Image"].toString()});
        add("Command", {(QStringList(d["Path"].toString()) + strings(d["Args"])).join(' ')});
        add("Ports", ports);
        add("Folders and volumes", folders);
        add("Networks", d["NetworkSettings"]["Networks"].toObject().keys());
        add("Restarts", {restart == "always" ? "always" : restart == "unless-stopped" ? "always, unless you stop it" : restart == "on-failure" ? "when it crashes" : "never"});
        add("Id", {d["Id"].toString().left(12)});
        const auto env = strings(d["Config"]["Env"]);
        grid->addWidget(label("Environment", 1, QFont::Normal, true), row, 0, Qt::AlignTop);
        auto *values = words(env.join('\n'));
        values->hide();
        grid->addWidget(values, row, 1);
        if (env.isEmpty()) values->setText("none"), values->show();
        else {
            auto *show = new Button(Button::Plain, {}, "Show " + plural(env.size(), "value"), "They may contain passwords");
            connect(show, &QPushButton::clicked, values, [=] { show->hide(), values->show(); });
            grid->addWidget(show, row, 1, Qt::AlignLeft | Qt::AlignTop);
        }
        grid->setRowStretch(row + 1, 1);
        return w;
    }

    // ---- images ----

    QWidget *imagesPage() {
        images = new List({"Image", "Used by", "Last used", "Size", ""});
        images->widths({170, 130, 120, 96});
        images->sortByColumn(3, Qt::DescendingOrder);
        const auto remove = [this](const QList<QTreeWidgetItem *> &list) {
            if (list.isEmpty()) return;
            QStringList names;
            QList<Call> calls;
            for (auto *i : list) names << i->text(0), calls << Call{"DELETE", "/images/" + enc(static_cast<Row *>(i)->id()), {}};
            const QString what = names.size() == 1 ? names.first() : plural(names.size(), "image");
            if (sure("Delete " + what + "?", (names.size() > 1 ? names.join(", ") + "\n\n" : QString()) + "You can download it again if it came from a registry. Images you built are gone.", "Delete")) act(calls, "Deleted " + what);
        };
        action(images, "play", "Run", [this] { if (auto l = images->selectedItems(); l.size() == 1) runDialog(static_cast<Row *>(l.first())->id()); });
        auto *del = action(images, "trash", "Delete", [=, this] { remove(images->selectedItems()); });
        del->setShortcuts({Qt::Key_Delete, Qt::Key_Backspace});
        del->setShortcutContext(Qt::WidgetShortcut);
        images->hit = [=, this](Row *row, const QString &what) {
            if (what == "play") runDialog(row->id());
            else if (what == "trash") remove({row});
        };
        auto *top = header(Images, "Images", {search(Images, "Find an image"), runButton()});
        return stack({top, shelve(Images, images, new Empty("image", "No images yet", "Running an image downloads it, and then it shows up here.", runButton()))});
    }

    void showImages() {
        double total = 0, largest = 1;
        QHash<QString, int> users;
        QSet<QString> running;
        for (const auto &c : std::as_const(known)) {
            users[c["ImageID"].toString()]++;
            if (isUp(c)) running << c["ImageID"].toString();
        }
        const auto now = QDateTime::currentSecsSinceEpoch();
        for (const QJsonValue i : std::as_const(imageList)) total += i["Size"].toDouble(), largest = qMax(largest, i["Size"].toDouble());
        fill(images, imageList, [&](const QJsonObject &i) {
            const QString tag = i["RepoTags"][0].toString(), id = i["Id"].toString();
            const bool named = !tag.isEmpty() && tag != "<none>:<none>";
            auto *row = new Row({named ? tag : "Untagged image"});
            List::height(row, 60);
            row->setData(0, Qt::UserRole, named ? tag : id);
            row->setData(0, List::Glyph, "image");
            row->setData(0, List::Pill, int(users.value(id) ? Tone::Accent : Tone::Plain));
            row->setData(0, List::Sub, id.section(':', -1).left(12) + ", made " + ago(now - qint64(i["Created"].toDouble())));
            const int n = users.value(id);
            row->number(1, n ? plural(n, "container") : "Not used", n);
            row->setData(1, List::Pill, int(n ? Tone::Accent : Tone::Plain));
            // Docker's own engine does not keep track of this.
            const double used = running.contains(id) ? double(now) : i["LastUsed"].toDouble(), bytes = i["Size"].toDouble();
            row->number(2, running.contains(id) ? "In use now" : used ? ago(now - qint64(used)) : "Not known", used);
            row->number(3, sizeText(bytes), bytes);
            row->setData(3, List::Share, bytes / largest);
            row->setData(4, List::Buttons, n ? QStringList{"play|Run"} : QStringList{"trash|Delete", "play|Run"});
            return row;
        });
        nav[Images]->setNote(imageList.isEmpty() ? QString() : QString::number(imageList.size()));
        subtitle[Images]->setText(imageList.isEmpty() ? " " : plural(imageList.size(), "image") + ", " + sizeText(total));
        shelves[Images]->setCurrentIndex(imageList.isEmpty());
        applyFilter();
    }

    // ---- volumes ----

    QWidget *volumesPage() {
        volumes = new List({"Volume", "Used by", ""});
        volumes->widths({300, 150});
        volumes->setSelectionMode(QAbstractItemView::SingleSelection);
        const auto rename = [this](const QString &from) {
            bool ok = false;
            const QString to = QInputDialog::getText(this, "Rename volume", "New name for " + from.toHtmlEscaped() + ":", QLineEdit::Normal, from, &ok).trimmed();
            if (ok && !to.isEmpty() && to != from) act({{"POST", "/_cr8/volumes/rename?from=" + enc(from) + "&to=" + enc(to), {}}}, "Renamed to " + to);
        };
        const auto picked = [this] { return volumes->selectedItems().isEmpty() ? QString() : volumes->selectedItems().first()->text(0); };
        auto *look = action(volumes, "folder", "Browse files", [=, this] { if (!picked().isEmpty()) browseVolume(picked()); });
        connect(volumes, &QTreeWidget::itemDoubleClicked, look, &QAction::trigger);
        action(volumes, "camera", "Save a snapshot", [=, this] { if (!picked().isEmpty()) snap(picked()); });
        action(volumes, "back", "Snapshots…", [=, this] { if (!picked().isEmpty()) snapshotDialog(picked()); });
        action(volumes, "save", "Back up…", [=, this] { if (!picked().isEmpty()) backUp(picked()); });
        action(volumes, "rename", "Rename…", [=] { if (!picked().isEmpty()) rename(picked()); });
        volumes->hit = [=, this](Row *row, const QString &what) {
            if (what == "folder") browseVolume(row->id());
            else if (what == "save") backUp(row->id());
            else if (what == "rename") rename(row->id());
            else if (what == "camera") snap(row->id());
            else if (what == "back") snapshotDialog(row->id());
        };
        auto *backups = new Button(Button::Plain, "save", "Backups");
        backups->setToolTip("Save all volumes to a folder every day");
        connect(backups, &QPushButton::clicked, this, [this] { get("/_cr8/backups", [this](const QJsonDocument &now) { backupsDialog(now); }); });
        auto *top = header(Volumes, "Volumes", {backups, search(Volumes, "Find a volume")});
        volumeViews = new QStackedWidget;
        volumeViews->addWidget(stack({top, shelve(Volumes, volumes, new Empty("volume", "No volumes yet", "Volumes keep data when a container is deleted. They show up here once a container uses one."))}));
        volumeViews->addWidget(filesPage());
        return volumeViews;
    }

    void showVolumes() {
        QHash<QString, QStringList> users;
        for (const auto &c : std::as_const(known)) {
            for (const QJsonValue m : c["Mounts"].toArray()) users[m["Name"].toString()] << nameOf(c);
        }
        fill(volumes, volumeList, [&](const QJsonObject &v) {
            const QString name = v["Name"].toString();
            const auto by = users.value(name);
            auto *row = new Row({name, by.isEmpty() ? "Not used" : by.join(", ")});
            List::height(row, 60);
            row->setData(0, Qt::UserRole, name);
            row->setData(0, List::Glyph, "volume");
            row->setData(0, List::Pill, int(by.isEmpty() ? Tone::Plain : Tone::Accent));
            const auto saved = snapshotsOf(name);
            row->setData(0, List::Sub, saved.isEmpty() ? v["Mountpoint"].toString() : plural(saved.size(), "snapshot") + ", the last " + ago(QDateTime::currentSecsSinceEpoch() - qint64(saved.first()["Created"].toDouble() / 1e9)));
            row->setData(1, List::Pill, int(by.isEmpty() ? Tone::Plain : Tone::Accent));
            // The service only renames a volume no container has.
            QStringList buttons;
            if (by.isEmpty()) buttons << "rename|Rename";
            buttons << "save|Back up";
            if (snapshots && !saved.isEmpty()) buttons << "back|Go back to a snapshot";
            if (snapshots) buttons << "camera|Save a snapshot";
            buttons << "folder|Browse files";
            row->setData(2, List::Buttons, buttons);
            return row;
        });
        nav[Volumes]->setNote(volumeList.isEmpty() ? QString() : QString::number(volumeList.size()));
        subtitle[Volumes]->setText(volumeList.isEmpty() ? " " : plural(volumeList.size(), "volume"));
        shelves[Volumes]->setCurrentIndex(volumeList.isEmpty());
        applyFilter();
        // Someone may have deleted or renamed the one that is open.
        if (!browsed.isEmpty() && std::none_of(volumeList.begin(), volumeList.end(), [this](const auto &v) { return v.toObject()["Name"] == browsed; })) closeFiles();
    }

    // ---- files in a volume ----

    // Folders stay on top, whichever way the list is sorted.
    struct FileRow : Row {
        using Row::Row;
        bool isFolder() const { return data(0, List::Glyph) == "folder"; }
        bool operator<(const QTreeWidgetItem &other) const override {
            const auto &o = static_cast<const FileRow &>(other);
            if (isFolder() == o.isFolder()) return Row::operator<(other);
            return isFolder() == (!treeWidget() || treeWidget()->header()->sortIndicatorOrder() == Qt::AscendingOrder);
        }
    };

    QWidget *filesPage() {
        auto *top = new QWidget;
        auto *l = new QHBoxLayout(top);
        l->setContentsMargins(14, 16, 20, 8);
        l->setSpacing(8);
        auto *leave = new Button(Button::Ghost, "back", {}, "All volumes");
        connect(leave, &QPushButton::clicked, this, [this] { closeFiles(); });
        l->addWidget(leave);
        auto *words = new QVBoxLayout;
        words->setSpacing(2);
        words->addWidget(filesTitle = label(" ", 1.6, QFont::DemiBold));
        words->addWidget(filesAbout = label(" ", 1, QFont::Normal, true));
        for (auto *w : {filesTitle, filesAbout}) w->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred); // names can be long
        l->addLayout(words, 1);
        fileFilter = new QLineEdit;
        fileFilter->setPlaceholderText("Find in this folder");
        fileFilter->setClearButtonEnabled(true);
        fileFilter->addAction(lineIcon("search"), QLineEdit::LeadingPosition);
        fileFilter->setFixedWidth(220);
        fileFilter->setToolTip(keyName(QKeySequence::Find));
        connect(fileFilter, &QLineEdit::textChanged, this, [this] { filterFiles(); });
        l->addWidget(fileFilter);
        auto *again = new Button(Button::Plain, "restart", {}, "Read it again");
        connect(again, &QPushButton::clicked, this, [this] { openFolder(folder); });
        l->addWidget(again);

        auto *where = new QWidget;
        auto *line = new QHBoxLayout(where);
        line->setContentsMargins(14, 0, 20, 8);
        line->addWidget(filesUp = new Button(Button::Ghost, "folder", "Up", "The folder above this one"));
        connect(filesUp, &QPushButton::clicked, this, [this] { folderUp(); });
        line->addWidget(filesPath = label(" ", 1, QFont::Normal, true), 1);
        filesPath->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);

        files = new List({"Name", "Changed", "Size", ""});
        files->setObjectName("files");
        files->widths({150, 100, 90});
        files->numbers({2});
        files->setSelectionMode(QAbstractItemView::SingleSelection);
        const auto enter = [this](QTreeWidgetItem *i) { if (i && static_cast<FileRow *>(i)->isFolder()) openFolder(inFolder(i->text(0))); };
        const auto picked = [this] { return files->selectedItems().value(0); };
        auto *open = action(files, "folder", "Open", [=] { enter(picked()); });
        open->setShortcuts({Qt::Key_Return, Qt::Key_Enter});
        auto *up = action(files, "back", "Up", [this] { folderUp(); });
        up->setShortcut(Qt::Key_Backspace);
        auto *save = action(files, "save", "Save a copy…", [=, this] { if (picked()) saveFile(inFolder(picked()->text(0))); });
        for (auto *a : {open, up}) a->setShortcutContext(Qt::WidgetShortcut);
        open->setEnabled(false);
        save->setEnabled(false);
        connect(files, &QTreeWidget::itemDoubleClicked, this, enter);
        connect(files, &QTreeWidget::itemSelectionChanged, this, [=, this] {
            auto *i = static_cast<FileRow *>(picked());
            const bool file = i && i->data(0, List::Glyph) == "file";
            open->setEnabled(i && i->isFolder());
            save->setEnabled(file);
            if (file) showFile(i);
            else hideFile();
        });
        files->hit = [=, this](Row *row, const QString &what) {
            if (what == "right") enter(row);
            else if (what == "save") saveFile(inFolder(row->text(0)));
        };

        previewPanel = new QWidget;
        auto *all = new QVBoxLayout(previewPanel);
        all->setContentsMargins(0, 0, 0, 0);
        all->setSpacing(0);
        auto *head = new QHBoxLayout;
        head->setContentsMargins(20, 8, 14, 6);
        head->setSpacing(10);
        head->addWidget(previewName = label({}, 1.15, QFont::DemiBold), 1);
        previewName->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
        head->addWidget(previewAbout = label({}, 0.92, QFont::Normal, true));
        head->addWidget(bound(save, Button::Plain, "save", "Save a copy"));
        auto *close = new Button(Button::Ghost, "close", {}, "Close");
        connect(close, &QPushButton::clicked, files, &QTreeWidget::clearSelection);
        head->addWidget(close);
        all->addLayout(head);
        preview = new QPlainTextEdit;
        preview->setReadOnly(true);
        preview->setFont(QFontDatabase::systemFont(QFontDatabase::FixedFont));
        preview->setFrameShape(QFrame::NoFrame);
        preview->setLineWrapMode(QPlainTextEdit::NoWrap);
        preview->document()->setDocumentMargin(14);
        all->addWidget(preview, 1);
        previewPanel->hide();

        fileShelf = new QStackedWidget;
        fileShelf->addWidget(files);
        fileShelf->addWidget(noFiles = new Empty("folder", {}, {}));
        auto *both = new QSplitter(Qt::Vertical);
        both->setHandleWidth(7);
        both->addWidget(fileShelf);
        both->addWidget(previewPanel);
        both->setSizes({360, 320});
        both->setChildrenCollapsible(false);
        return stack({top, where, both});
    }

    QString inFolder(const QString &name) const { return folder.isEmpty() ? name : folder + '/' + name; }
    QString filePath(const QString &what, const QString &path) const { return "/_cr8/volumes/" + what + "?name=" + enc(browsed) + "&path=" + enc(path); }

    void browseVolume(const QString &name) {
        browsed = name;
        filesTitle->setText(name);
        volumeViews->setCurrentIndex(1);
        openFolder({});
    }

    void closeFiles() {
        filesAsked++;
        browsed.clear();
        hideFile();
        files->clear();
        volumeViews->setCurrentIndex(0);
    }

    void folderUp() { if (!folder.isEmpty()) openFolder(folder.contains('/') ? folder.section('/', 0, -2) : QString()); }

    void openFolder(const QString &path) {
        const int asked = ++filesAsked;
        folder = path;
        hideFile();
        files->clear();
        fileFilter->clear();
        filesUp->setEnabled(!path.isEmpty());
        const QString full = '/' + path;
        filesPath->setText(full.size() > 80 ? "…" + full.right(79) : full);
        filesAbout->setText("Reading");
        say("Reading the folder", "In a large volume of another engine this can take a while.");
        get(filePath("files", path), [=, this](const QJsonDocument &d) { if (asked == filesAsked) showFiles(d); }, [=, this](const QString &e, int code) {
            if (asked != filesAsked) return;
            filesAbout->setText(" ");
            say("This folder cannot be shown", code == 404 ? "The engine that runs is older than this window and cannot show files yet. Update or restart Cr8." : e);
        });
    }

    void say(const QString &title, const QString &text) {
        noFiles->title->setText(title);
        noFiles->text->setText(text);
        fileShelf->setCurrentIndex(1);
    }

    void showFiles(const QJsonDocument &d) {
        QList<QTreeWidgetItem *> rows;
        for (const QJsonValue v : d["Files"].toArray()) {
            const QString kind = v["Kind"].toString();
            auto *row = new FileRow;
            row->setText(0, v["Name"].toString());
            List::height(row, 44);
            row->setData(0, List::Glyph, kind == "folder" ? "folder" : kind == "file" ? "file" : kind == "link" ? "right" : "settings");
            row->setData(0, List::Pill, int(kind == "folder" ? Tone::Accent : Tone::Plain));
            if (kind == "link") row->setData(0, List::Sub, "Link to " + v["Link"].toString());
            if (kind == "other") row->setData(0, List::Sub, "A socket, pipe or device");
            if (v["Changed"].isDouble()) row->number(1, ago(qMax(0LL, QDateTime::currentSecsSinceEpoch() - v["Changed"].toInteger())), v["Changed"].toDouble());
            if (kind == "file" && v["Size"].isDouble()) row->number(2, fileSize(v["Size"].toDouble()), v["Size"].toDouble());
            row->setTextAlignment(2, Qt::AlignRight | Qt::AlignVCenter);
            if (kind == "folder") row->setData(3, List::Buttons, QStringList{"right|Open"});
            if (kind == "file") row->setData(3, List::Buttons, QStringList{"save|Save a copy"});
            rows << row;
        }
        files->addTopLevelItems(rows);
        files->scrollToTop();
        filesAbout->setText(d["More"].toBool() ? "More than " + plural(rows.size(), "item") + ", and not all are shown" : plural(rows.size(), "item"));
        filterFiles();
        if (rows.isEmpty()) say("Nothing in here", folder.isEmpty() ? "This volume is empty." : "This folder is empty.");
        else if (page == Volumes) files->setFocus();
    }

    void filterFiles() {
        const QString want = fileFilter->text().trimmed();
        int visible = 0;
        for (int i = 0; i < files->topLevelItemCount(); i++) {
            const bool hide = !files->topLevelItem(i)->text(0).contains(want, Qt::CaseInsensitive);
            files->topLevelItem(i)->setHidden(hide);
            visible += !hide;
        }
        if (!files->topLevelItemCount()) return;
        if (visible) fileShelf->setCurrentIndex(0);
        else say("No file matches", "Nothing in this folder is called " + want + ".");
    }

    void hideFile() {
        previewAsked++;
        previewPanel->hide();
        preview->clear();
    }

    void showFile(Row *row) {
        constexpr int most = 256 << 10;
        const int asked = ++previewAsked;
        const QString name = row->text(0);
        previewName->setText(name);
        previewAbout->setText(row->text(2));
        preview->setPlainText("Reading");
        previewPanel->show();
        // One byte more than is shown tells whether there is more.
        auto *r = send("GET", filePath("file", inFolder(name)) + "&limit=" + QString::number(most + 1));
        connect(r, &QNetworkReply::finished, this, [=, this] {
            if (asked != previewAsked) return;
            const QByteArray data = r->readAll();
            if (r->error() != QNetworkReply::NoError) return preview->setPlainText(errorOf(r, data));
            if (data.isEmpty()) return preview->setPlainText("This file is empty.");
            if (data.contains('\0')) return preview->setPlainText("This is not a text file. Save a copy to open it with another program.");
            if (data.size() > most) previewAbout->setText("The first 256 KB of " + previewAbout->text());
            preview->setPlainText(QString::fromUtf8(data.left(most)));
        });
    }

    void saveFile(const QString &path) {
        const QString name = path.section('/', -1);
        const QString to = pickFile("Save a copy of " + name, name, {});
        if (!to.isEmpty()) download(filePath("file", path), to, "Saving " + name, "The copy failed: ");
    }

    // Newest first.
    QList<QJsonObject> snapshotsOf(const QString &volume) const {
        QList<QJsonObject> out;
        for (const QJsonValue s : snapshotList) if (s["Volume"] == volume) out << s.toObject();
        return out;
    }

    void snap(const QString &volume, const QString &name = {}) {
        if (!snapshots) return warn("Only Cr8's own engine has snapshots, on Linux and macOS.");
        toast->say("Saving " + volume, Tone::Plain, 0);
        act({{"POST", "/_cr8/snapshots?volume=" + enc(volume) + "&name=" + enc(name), {}}}, "Saved a snapshot of " + volume);
    }

    void snapshotDialog(const QString &volume) {
        if (!snapshots) return warn("Only Cr8's own engine has snapshots, on Linux and macOS.");
        auto *d = new QDialog(this);
        d->setObjectName("snapshots");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle("Snapshots of " + volume);
        d->resize(640, 420);
        auto *l = new QVBoxLayout(d);
        l->setContentsMargins(20, 16, 20, 16);
        l->setSpacing(12);
        l->addWidget(words("Going back stops the containers that use this volume, and starts them again. How it is now is saved first.", true));
        auto *all = new List({"Saved", "Size", "", ""});
        all->widths({90, 100, 44});
        all->sortByColumn(0, Qt::DescendingOrder);
        fill(all, QJsonDocument::fromVariant([&] { QVariantList v; for (const auto &s : snapshotsOf(volume)) v << s.toVariantMap(); return v; }()).array(), [&](const QJsonObject &s) {
            const double made = s["Created"].toDouble() / 1e9;
            const QString when = QLocale().toString(QDateTime::fromSecsSinceEpoch(qint64(made)), QLocale::ShortFormat);
            auto *row = new Row({QString()});
            row->number(0, s["Name"].toString().isEmpty() ? when : s["Name"].toString(), made);
            List::height(row, 52);
            row->setData(0, Qt::UserRole, s["Id"].toString());
            row->setData(0, List::Sub, when + ", " + sizeText(s["New"].toDouble()) + " new");
            row->number(1, sizeText(s["Size"].toDouble()), s["Size"].toDouble());
            row->setData(2, List::Links, QStringList{"Go back"});
            row->setData(3, List::Buttons, QStringList{"trash|Delete"});
            return row;
        });
        const QString path = "/_cr8/snapshots/" + enc(volume) + "/";
        all->hit = [=, this](Row *row, const QString &what) {
            const QString id = row->id(), name = row->text(0);
            if (what == "trash" && sure("Delete this snapshot?", name + "\n\nThe volume itself stays as it is.", "Delete")) {
                act({{"DELETE", path + enc(id), {}}}, "Deleted the snapshot");
                d->close();
            } else if (what.startsWith("link ")) {
                toast->say("Putting " + volume + " back", Tone::Plain, 0);
                act({{"POST", path + enc(id) + "/restore", {}}}, volume + " is back at: " + name);
                d->close();
            }
        };
        l->addWidget(all, 1);
        auto *line = new QHBoxLayout;
        auto *name = new QLineEdit;
        name->setPlaceholderText("Name for a new one, like: before the migration");
        name->setMaxLength(100);
        auto *add = new Button(Button::Primary, "camera", "Save a snapshot");
        connect(add, &QPushButton::clicked, d, [=, this] { snap(volume, name->text().trimmed()); d->close(); });
        line->addWidget(name, 1);
        line->addWidget(add);
        l->addLayout(line);
        d->open();
    }

    // ---- devices ----

    // What is plugged in, and which containers share it.
    QWidget *devicesPage() {
        devices = new List({"Device", "Containers", ""});
        devices->widths({260, 150});
        const auto open = [this](const QString &id) {
            for (const QString key : {"Devices", "Free"}) for (const QJsonValue v : deviceList[key].toArray()) if (v["Id"].toString() == id) return deviceDialog(v.toObject());
        };
        connect(devices, &QTreeWidget::itemDoubleClicked, this, [=](QTreeWidgetItem *i) { open(static_cast<Row *>(i)->id()); });
        devices->hit = [=, this](Row *row, const QString &what) {
            if (what == "close") letGo(row->text(0));
            else open(row->id());
        };
        auto *path = new Button(Button::Plain, "plus", "Add by path", "For a device that is not in the list");
        connect(path, &QPushButton::clicked, this, [this] {
            bool ok = false;
#ifdef Q_OS_MACOS
            const QString example = "/dev/cu.";
#else
            const QString example = "/dev/";
#endif
            const QString p = QInputDialog::getText(this, "Add a device", "Path of the device:", QLineEdit::Normal, example, &ok).trimmed();
            if (ok && !p.isEmpty() && p != example) deviceDialog({{"Id", p}, {"Title", p}, {"Here", true}});
        });
#ifdef Q_OS_MACOS
        const QString none = "Plug in an Arduino, a Zigbee stick or another device with a serial port, and share it among containers. macOS does not let Cr8 pass on other USB devices or the graphics card.";
#else
        const QString none = "Plug in a USB device, and share it like a graphics card among as many containers as you like.";
#endif
        connect(&deviceTimer, &QTimer::timeout, this, [this] { if (page == Devices && !isMinimized()) askDevices(); });
        deviceTimer.start(3000);
        return stack({header(Devices, "Devices", {path, search(Devices, "Find a device")}), shelve(Devices, devices, new Empty("device", "Nothing is plugged in", none))});
    }

    void askDevices() {
        get("/_cr8/devices", [this](const QJsonDocument &d) {
            if (d.object() == deviceList) return;
            deviceList = d.object();
            showDevices();
        }, [this](const QString &, int code) {
            if (code == 404) shelf(Devices)->text->setText("This engine cannot hand devices to containers. The one of Cr8 can.");
        });
    }

    void showDevices() {
        QJsonArray all = deviceList["Devices"].toArray();
        const auto mine = all.size();
        for (const QJsonValue f : deviceList["Free"].toArray()) all << f;
        fill(devices, all, [&](const QJsonObject &d) {
            const bool taken = d.contains("Name"), here = !taken || d["Here"].toBool();
            QStringList users;
            for (const QJsonValue c : d["Containers"].toArray()) users << c["Name"].toString();
            auto *row = new Row({taken ? d["Name"].toString() : d["Title"].toString(), !taken ? "Not shared" : users.isEmpty() ? "No container" : users.join(", ")});
            List::height(row, 60);
            row->setData(0, Qt::UserRole, d["Id"].toString());
            row->setData(0, List::Glyph, "device");
            row->setData(0, List::Pill, int(!here ? Tone::Plain : taken ? Tone::Accent : Tone::Plain));
            QStringList about;
            if (taken) about << d["Title"].toString();
            if (!d["Kind"].toString().isEmpty()) about << d["Kind"].toString();
            if (!here) about << "unplugged, comes back to its containers by itself";
            row->setData(0, List::Sub, about.join(", "));
            row->setData(1, List::Pill, int(!users.isEmpty() ? here ? Tone::Good : Tone::Plain : Tone::Plain));
            if (taken) row->setData(2, List::Buttons, QStringList{"close|Let go of it", "network|Choose containers"});
            else row->setData(2, List::Links, QStringList{"Share"});
            return row;
        });
        nav[Devices]->setNote(mine ? QString::number(mine) : QString());
        subtitle[Devices]->setText(mine ? plural(mine, "device") + " shared with containers" : " ");
        shelves[Devices]->setCurrentIndex(all.isEmpty());
        applyFilter();
    }

    void letGo(const QString &name) {
        if (sure("Let go of " + name + "?", "It is taken from all containers. A drive can be unplugged after that.", "Let go")) act({{"DELETE", "/_cr8/devices/" + enc(name), {}}}, "Cr8 let go of " + name);
    }

    // Which containers have a device. One that Cr8 does not have yet is taken in first.
    void deviceDialog(const QJsonObject &device) {
        if (findChild<QDialog *>("device")) return;
        const bool taken = device.contains("Name");
        const QString title = device["Title"].toString(), known_ = device["Name"].toString();
        auto *d = new QDialog(this);
        d->setObjectName("device");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle(taken ? known_ : "Share " + title);
        d->resize(520, 460);
        auto *l = new QVBoxLayout(d);
        l->setContentsMargins(20, 16, 20, 16);
        l->setSpacing(12);
        l->addWidget(words("Every ticked container can use it, all at the same time. Those that run get it right away.", true));
        auto *name = new QLineEdit;
        name->setObjectName("name");
        name->setPlaceholderText("Name, made from the device if left empty");
        name->setVisible(!taken);
        l->addWidget(name);
        QSet<QString> had;
        for (const QJsonValue c : device["Containers"].toArray()) had << c["Name"].toString();
        QStringList all = had.values();
        for (const auto &c : std::as_const(known)) if (!had.contains(nameOf(c))) all << nameOf(c);
        all.sort();
        auto *list = new List({"Container"});
        list->setSelectionMode(QAbstractItemView::NoSelection);
        for (const auto &c : std::as_const(all)) {
            auto *row = new Row({c});
            List::height(row, 36);
            row->setData(0, Qt::UserRole, c);
            row->setCheckState(0, had.contains(c) ? Qt::Checked : Qt::Unchecked);
            list->addTopLevelItem(row);
        }
        l->addWidget(list, 1);
        const bool drive = device["Kind"].toString() == "drive";
        const bool card = device["Kind"].toString() == "graphics";
        l->addWidget(words(QString(card ? "In a container it is at its usual place, like /dev/dri or /dev/nvidia0, and at /dev/cr8/%1. What NVIDIA's driver needs comes with it." : drive ? "In a container its files are at /media/%1." : "In a container it is at /dev/cr8/%1.").arg(taken ? known_ : "NAME") + (device["Kind"].toString() == "serial port" ? " What the device sends goes to every container. Let only one of them write at a time." : ""), true));
        auto *state = words({});
        state->setStyleSheet("color: " + Colors::now().red.name());
        state->hide();
        l->addWidget(state);
        auto *yes = new Button(Button::Primary, "check", taken ? "Save" : "Share");
        const auto failed = [=](const QString &e, int) {
            state->setText(e);
            state->show();
            yes->setEnabled(true);
        };
        const auto connectAll = [=, this](const QString &n) {
            QList<Call> calls;
            for (int i = 0; i < list->topLevelItemCount(); i++) {
                const QString c = list->topLevelItem(i)->text(0);
                const bool on = list->topLevelItem(i)->checkState(0) == Qt::Checked;
                if (on != had.contains(c)) calls << Call{"POST", "/_cr8/devices/" + enc(n) + (on ? "/connect" : "/disconnect") + "?container=" + enc(c), {}};
            }
            d->close();
            if (calls.isEmpty()) good(taken ? "Nothing changed" : "Cr8 has it, as " + n), askDevices();
            else act(calls, "Changed who has " + n);
        };
        connect(yes, &QPushButton::clicked, d, [=, this] {
            if (taken) return connectAll(known_);
            yes->setEnabled(false);
            call("POST", "/_cr8/devices?id=" + enc(device["Id"].toString()) + "&name=" + enc(name->text().trimmed()), {}, [=, over = QPointer(d)](const QJsonDocument &made) { if (over) connectAll(made["Name"].toString()); }, [=, over = QPointer(d)](const QString &e, int code) { if (over) failed(e, code); });
        });
        auto *line = new QHBoxLayout;
        line->addStretch();
        line->addWidget(yes);
        l->addLayout(line);
        d->open();
    }

    // Backups that make themselves: where to, how often, and what there is.
    void backupsDialog(const QJsonDocument &now) {
        if (findChild<QDialog *>("backups")) return;
        auto *d = new QDialog(this);
        d->setObjectName("backups");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle("Backups");
        d->resize(720, 520);
        auto *l = new QVBoxLayout(d);
        l->setContentsMargins(20, 16, 20, 16);
        l->setSpacing(12);
        l->addWidget(words("Saves every ticked volume to a folder, best on another drive. A database is only paused for a moment. The oldest backups go once there is a new one.", true));
        auto *where = new QHBoxLayout;
        auto *folder = new QLineEdit(now["Folder"].toString());
        folder->setObjectName("folder");
        folder->setPlaceholderText("Folder for the backups");
        auto *pick = new Button(Button::Plain, "folder", "Choose…");
        connect(pick, &QPushButton::clicked, d, [=] {
            if (const auto dir = QFileDialog::getExistingDirectory(d, "Choose a folder for the backups"); !dir.isEmpty()) folder->setText(dir);
        });
        where->addWidget(folder, 1);
        where->addWidget(pick);
        l->addLayout(where);
        auto *how = new QHBoxLayout;
        auto *every = new QComboBox;
        for (const auto &[hours, name] : {std::pair(1, "Every hour"), std::pair(6, "Every 6 hours"), std::pair(24, "Every day"), std::pair(168, "Every week")}) every->addItem(name, hours);
        const int hours = now["Every"].toInt(24);
        if (every->findData(hours) < 0) every->addItem(QString("Every %1 hours").arg(hours), hours); // set with the command
        every->setCurrentIndex(every->findData(hours));
        auto *keep = new QSpinBox;
        keep->setRange(1, 10000);
        keep->setPrefix("Keep ");
        keep->setSuffix(" of each");
        keep->setValue(now["Keep"].toInt(7));
        keep->setMinimumWidth(150);
        how->addWidget(every);
        how->addWidget(keep);
        how->addStretch();
        l->addLayout(how);
        const bool on = now["On"].toBool();
        const auto when = [](const QJsonValue &at) { return QLocale().toString(QDateTime::fromSecsSinceEpoch(qint64(at.toDouble())), QLocale::ShortFormat); };
        const QString problem = now["Problem"].toString(), busy = now["Busy"].toString();
        auto *state = words(!problem.isEmpty() ? problem : !busy.isEmpty() ? "Saving " + busy + " right now." : on ? "On. The next round begins " + when(now["Next"]) + "." : "Off.", problem.isEmpty());
        l->addWidget(state);
        auto *all = new List({"Volume", "Backups", ""});
        all->widths({170, 110});
        all->setSelectionMode(QAbstractItemView::NoSelection);
        fill(all, now["Volumes"].toArray(), [&](const QJsonObject &v) {
            const QString name = v["Name"].toString(), wrong = v["Problem"].toString();
            const int count = v["Count"].toInt();
            auto *row = new Row({name});
            List::height(row, 56);
            row->setData(0, Qt::UserRole, name);
            row->setCheckState(0, v["Skip"].toBool() ? Qt::Unchecked : Qt::Checked);
            row->setData(0, List::Sub, !wrong.isEmpty() ? "Failed: " + wrong : v["At"].toDouble() ? "last " + when(v["At"]) : "not saved yet");
            row->number(1, count ? QString("%1, %2").arg(count).arg(sizeText(v["Size"].toDouble())) : "None", count);
            row->setData(1, List::Pill, int(!wrong.isEmpty() ? Tone::Bad : count ? Tone::Good : Tone::Plain));
            if (count) row->setData(2, List::Links, QStringList{"Put back"});
            return row;
        });
        all->hit = [=, this](Row *row, const QString &what) {
            if (what == "link Put back") restoreDialog(row->id(), d);
        };
        l->addWidget(all, 1);
        const auto send = [=, this](bool turn, const std::function<void()> &then) {
            QJsonArray skip;
            for (int i = 0; i < all->topLevelItemCount(); i++) if (all->topLevelItem(i)->checkState(0) == Qt::Unchecked) skip << all->topLevelItem(i)->data(0, Qt::UserRole).toString();
            const QJsonObject wish{{"On", turn}, {"Folder", folder->text().trimmed()}, {"Every", every->currentData().toInt()}, {"Keep", keep->value()}, {"Skip", skip}};
            call("POST", "/_cr8/backups", QJsonDocument(wish).toJson(QJsonDocument::Compact), [=](auto &) { d->close(); then(); }, [=](const QString &e, int) { state->setText(e); state->setStyleSheet("color: " + Colors::now().red.name()); });
        };
        auto *line = new QHBoxLayout;
        if (on) {
            auto *off = new Button(Button::Plain, "close", "Turn off");
            connect(off, &QPushButton::clicked, d, [=, this] { send(false, [this] { good("No more backups are made. Those there are stay"); }); });
            line->addWidget(off);
        }
        line->addStretch();
        if (on) {
            auto *run = new Button(Button::Plain, "save", "Save and back up now");
            connect(run, &QPushButton::clicked, d, [=, this] {
                send(true, [this] {
                    toast->say("Backing up", Tone::Plain, 0);
                    call("POST", "/_cr8/backups/run", {}, [this](auto &) { good("Backed up all volumes"); });
                });
            });
            line->addWidget(run);
        }
        auto *yes = new Button(Button::Primary, "check", on ? "Save" : "Turn on");
        connect(yes, &QPushButton::clicked, d, [=, this] { send(true, [this, on] { good(on ? "Saved" : "Backups are on. The first round begins within a minute"); }); });
        line->addWidget(yes);
        l->addLayout(line);
        d->open();
    }

    void restoreDialog(const QString &volume, QDialog *over) {
        get("/_cr8/backups/files?volume=" + enc(volume), [=, this, over = QPointer(over)](const QJsonDocument &files) {
            if (!over) return;
            auto *d = new QDialog(over);
            d->setObjectName("restore");
            d->setAttribute(Qt::WA_DeleteOnClose);
            d->setWindowTitle("Put back " + volume);
            d->resize(520, 360);
            auto *l = new QVBoxLayout(d);
            l->setContentsMargins(20, 16, 20, 16);
            l->setSpacing(12);
            l->addWidget(words("Containers that use this volume stop and start again. How it is now is kept as a snapshot.", true));
            auto *all = new List({"Made", "Size", ""});
            all->widths({90, 110});
            fill(all, files.array(), [&](const QJsonObject &f) {
                const QString file = f["File"].toString();
                auto made = QDateTime::fromString(file.right(QString("2026-12-30 14.05.09 UTC.tar.gz").size()).left(19), "yyyy-MM-dd HH.mm.ss");
                made.setTimeZone(QTimeZone::UTC);
                auto *row = new Row({QString()});
                List::height(row, 44);
                row->number(0, QLocale().toString(made.toLocalTime(), QLocale::ShortFormat), double(made.toSecsSinceEpoch()));
                row->setData(0, Qt::UserRole, file);
                row->number(1, sizeText(f["Size"].toDouble()), f["Size"].toDouble());
                row->setData(2, List::Links, QStringList{"Put back"});
                return row;
            });
            all->sortByColumn(0, Qt::DescendingOrder);
            all->hit = [=, this](Row *row, const QString &what) {
                if (what != "link Put back") return;
                toast->say("Putting " + volume + " back", Tone::Plain, 0);
                act({{"POST", "/_cr8/backups/restore?volume=" + enc(volume) + "&file=" + enc(row->id()), {}}}, volume + " is back at: " + row->text(0));
                d->close();
                if (over) over->close();
            };
            l->addWidget(all, 1);
            d->open();
        });
    }

    void backUp(const QString &name) {
        const QString path = pickFile("Back up " + name, name + ".tar.gz", "Archives (*.tar.gz)");
        if (path.isEmpty()) return;
        download("/_cr8/volumes/export?name=" + enc(name), path, "Backing up " + name, "The backup failed: ");
    }

    void download(const QString &from, const QString &path, const QString &doing, const QString &failed) {
        // QSaveFile only puts the file in place when all of it was written, so half a file never looks like a whole one.
        auto file = std::make_shared<QSaveFile>(path);
        if (!file->open(QIODevice::WriteOnly)) return warn(path + ": " + file->errorString());
        auto *r = send("GET", from);
        auto refused = std::make_shared<QByteArray>();
        connect(r, &QNetworkReply::readyRead, this, [=, this] {
            const QByteArray data = r->readAll();
            if (r->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt() != 200) *refused += data;
            else if (file->write(data) != data.size()) return r->abort();
            toast->say(QString("%1, %2 so far").arg(doing, sizeText(file->pos())), Tone::Plain, 0);
        });
        connect(r, &QNetworkReply::finished, this, [=, this] {
            if (file->error() != QFileDevice::NoError) return warn(failed + file->errorString());
            if (r->error() != QNetworkReply::NoError) return warn(failed + errorOf(r, *refused));
            if (!file->commit()) return warn(failed + file->errorString());
            good("Saved " + path);
        });
    }

    // ---- networks ----

    QWidget *networksPage() {
        networks = new List({"Network", "Addresses", "Reaches", "Containers", ""});
        networks->widths({150, 130, 110, 120});
        networks->setSelectionMode(QAbstractItemView::SingleSelection);
        networks->hit = [this](Row *row, const QString &what) {
            const QString net = networkOf(row), id = row->parent() ? row->id() : QString();
            if (what == "plus") connectDialog(net);
            else if (what == "rename") moveNetwork(net);
            else if (what == "trash") removeNetworks({net});
            else if (what == "close") disconnect(net, id);
            else if (what == "copy") copy(row->text(1));
        };
        // The same as the buttons in a row, for the keyboard and the right mouse button. Only what is possible for that row.
        for (const auto &[name, glyph, text] : {std::tuple("plus", "plus", "Connect containers…"), std::tuple("rename", "rename", "Change addresses…"), std::tuple("copy", "copy", "Copy address"), std::tuple("close", "close", "Disconnect…"), std::tuple("trash", "trash", "Delete…")}) {
            auto *a = action(networks, glyph, text, [this, name = QString(name)] { if (auto l = networks->selectedItems(); !l.isEmpty()) networks->hit(static_cast<Row *>(l.first()), name); });
            const auto follow = [this, a, name = QString(name)] {
                const auto l = networks->selectedItems();
                const auto can = l.isEmpty() ? QStringList() : l.first()->data(4, List::Buttons).toStringList();
                const bool is = std::any_of(can.begin(), can.end(), [&](const QString &b) { return b.section('|', 0, 0) == name; });
                a->setEnabled(is), a->setVisible(is);
            };
            connect(networks, &QTreeWidget::itemSelectionChanged, this, follow);
            follow();
        }
        connect(networks, &QTreeWidget::itemCollapsed, this, [this](QTreeWidgetItem *i) { folded << i->text(0); });
        connect(networks, &QTreeWidget::itemExpanded, this, [this](QTreeWidgetItem *i) { folded.remove(i->text(0)); });

        ports = new List({"Port here", "In the container", "Container", "Open to", ""});
        ports->widths({130, 220, 190, 150});
        ports->setSelectionMode(QAbstractItemView::SingleSelection);
        ports->hit = [this](Row *row, const QString &what) {
            const QString id = row->id(), key = row->text(1);
            if (what == "globe") openLink(QUrl("http://localhost:" + row->text(0).section('/', 0, 0)));
            else if (what == "rename") edit(id);
            else if (what == "lock") setOpen(id, key, false);
            else if (what == "network") setOpen(id, key, true);
            else if (what == "search") askPort(row->text(0).section('/', 0, 0));
        };

        auto *switcher = new QWidget;
        auto *line = new QHBoxLayout(switcher);
        line->setContentsMargins(16, 0, 20, 10);
        line->setSpacing(4);
        netViews = new QStackedWidget;
        const char *views[]{"Networks", "Published ports", "Names", "Check"};
        for (int i = 0; i < 4; i++) {
            line->addWidget(netSegments[i] = new Button(Button::Segment, {}, views[i]));
            connect(netSegments[i], &QPushButton::toggled, this, [=, this](bool on) { if (on) netViews->setCurrentIndex(i), dressNetworkTools(); });
        }
        line->addStretch();

        const auto maker = [this] {
            auto *b = new Button(Button::Primary, "plus", "New network");
            connect(b, &QPushButton::clicked, this, [this] { networkDialog(); });
            return b;
        };
        netClean = new Button(Button::Plain, "clean", "Delete unused", "Networks that no container uses take up address ranges, until none is left for new ones");
        connect(netClean, &QPushButton::clicked, this, [this] { removeNetworks(unusedNetworks()); });
        netNew = maker();
        netViews->addWidget(networks);
        netViews->addWidget(portsView());
        netViews->addWidget(namesView());
        netViews->addWidget(checkView());
        netSegments[0]->setChecked(true);
        return stack({header(Networks, "Networks", {netClean, search(Networks, "Find a network or container"), netNew}), switcher, netViews});
    }

    QWidget *portsView() {
        auto *top = new QWidget;
        auto *l = new QHBoxLayout(top);
        l->setContentsMargins(20, 0, 20, 10);
        l->setSpacing(8);
        portField = new QLineEdit;
        portField->setObjectName("port");
        portField->setPlaceholderText("Port, like 5432");
        portField->setValidator(new QIntValidator(1, 65535, portField));
        portField->setFixedWidth(130);
        auto *ask = new Button(Button::Plain, "search", "What uses it?", "Also finds programs that are not containers");
        connect(ask, &QPushButton::clicked, this, [this] { askPort(portField->text()); });
        connect(portField, &QLineEdit::returnPressed, ask, &QPushButton::click);
        l->addWidget(portField);
        l->addWidget(ask);
        l->addWidget(portAnswer = words({}, true), 1);
        shelve(Networks, ports, new Empty("network", "No published ports", "Give a container a port when you run it, and it shows up here with who can reach it. Containers in one network reach each other without."));
        return stack({top, shelves[Networks]});
    }

    // Containers in the browser by name, without a published port.
    QWidget *namesView() {
        names = new List({"Address", "Container", "Port", ""});
        names->widths({280, 190, 120});
        names->setSelectionMode(QAbstractItemView::SingleSelection);
        names->hit = [this](Row *row, const QString &what) {
            if (what == "globe") openLink(QUrl(row->text(0)));
            else if (what == "copy") copy(row->text(0));
            else if (what == "help") QMessageBox::information(this, "Cr8", "Cr8 cannot tell which port " + row->text(1) + " listens on, because its image does not say.\n\nGive the container the label cr8.port, for example cr8.port=3000. In a compose file that goes under labels.");
        };
        connect(names, &QTreeWidget::itemActivated, this, [this](QTreeWidgetItem *i) { if (i->data(2, Qt::UserRole).toInt()) openLink(QUrl(i->text(0))); });
        auto *top = new QWidget;
        auto *l = new QHBoxLayout(top);
        l->setContentsMargins(20, 0, 20, 10);
        l->setSpacing(8);
        l->addWidget(namesAbout = words({}, true), 1);
        l->addWidget(namesOff = new Button(Button::Plain, "close", "Turn off names"));
        connect(namesOff, &QPushButton::clicked, this, [this] { setNames(false); });
        auto *on = new Button(Button::Primary, "globe", "Turn on names");
        connect(on, &QPushButton::clicked, this, [this] { setNames(true); });
        nameShelf = new QStackedWidget;
        nameShelf->addWidget(names);
        nameShelf->addWidget(new Empty("globe", "Open containers by name", "http://web.shop.localhost then leads to the service web of the project shop, and http://grafana.localhost to the container grafana. No port has to be published, so two projects never fight over one.\n\nThis uses port 80 of this computer. Only programs on this computer can use the names.", on));
        nameShelf->addWidget(new Empty("container", "No container is running", "Start one, and its name shows up here."));
        nameShelf->setCurrentIndex(1);
        return stack({top, nameShelf});
    }

    void setNames(bool on, int port = 0) {
        toast->say(on ? "Turning names on" : "Turning names off", Tone::Plain, 0);
        call("POST", QString("/_cr8/names?on=%1").arg(int(on)) + (port ? QString("&port=%1").arg(port) : QString()), {}, [=, this](const QJsonDocument &d) {
            showNames(d);
            good(on ? "Containers now open by name" : "Names are off");
        }, [=, this](const QString &e, int) {
            if (!on || port) return warn(e);
            toast->hide();
            // Most often a web server has port 80. The names work at any other port as well.
            if (sure("Use another port?", e.section(" Choose another", 0, 0) + "\n\nWith port 8000, the addresses are like http://web.shop.localhost:8000.", "Use port 8000")) setNames(true, 8000);
        });
    }

    void showNames(const QJsonDocument &d) {
        const bool on = d["On"].toBool();
        const auto list = d["Containers"].toArray();
        const QString problem = d["Problem"].toString();
        fill(names, list, [](const QJsonObject &o) {
            auto *row = new Row;
            List::height(row, 48);
            const int port = o["Port"].toInt();
            row->setText(0, o["Url"].toString());
            row->setData(0, Qt::UserRole, o["Id"].toString());
            QStringList more;
            for (const QJsonValue n : o["Names"].toArray()) more << n.toString();
            more.removeFirst(); // the one above
            if (!more.isEmpty()) row->setData(0, List::Sub, "also " + more.join(", "));
            row->setText(1, o["Container"].toString());
            row->number(2, port ? QString::number(port) : "Unknown", port);
            row->setData(2, Qt::UserRole, port);
            row->setData(3, List::Buttons, port ? QStringList{"copy|Copy address", "globe|Open in browser"} : QStringList{"help|Why is it unknown?"});
            return row;
        });
        nameShelf->setCurrentIndex(!on ? 1 : list.isEmpty() ? 2 : 0);
        namesOff->setVisible(on);
        namesAbout->setText(!on ? QString() : !problem.isEmpty() ? problem : "For web programs. Databases still need a published port or a container in the same network.");
        filterNetworks();
    }

    QWidget *checkView() {
        auto *all = new QWidget;
        auto *l = new QVBoxLayout(all);
        l->setContentsMargins(20, 0, 20, 20);
        l->setSpacing(12);
        netFindings = new QWidget;
        (new QVBoxLayout(netFindings))->setContentsMargins(0, 0, 0, 0);
        l->addWidget(netFindings);

        auto *card = new QFrame;
        tester = card;
        card->setObjectName("tester");
        auto *c = new QVBoxLayout(card);
        c->setContentsMargins(16, 12, 16, 14);
        c->setSpacing(10);
        c->addWidget(label("Test a connection", 1.15, QFont::DemiBold));
        c->addWidget(words("Tries it from inside the container, and says what is in the way if it does not work.", true));
        auto *row = new QHBoxLayout;
        row->setSpacing(12);
        const auto field = [&](const QString &title, QComboBox *&box, int stretch) {
            auto *f = new QVBoxLayout;
            f->setSpacing(4);
            auto *t = label(title, 0.92, QFont::Normal, true);
            f->addWidget(t);
            f->addWidget(box = new QComboBox);
            t->setBuddy(box);
            box->setMinimumHeight(34);
            box->setMinimumWidth(110);
            box->setSizeAdjustPolicy(QComboBox::AdjustToMinimumContentsLengthWithIcon);
            box->setAccessibleName(title);
            row->addLayout(f, stretch);
        };
        field("From", testFrom, 3);
        field("To", testTo, 3);
        field("Port", testPort, 1);
        testFrom->setObjectName("testFrom"), testTo->setObjectName("testTo"), testPort->setObjectName("testPort");
        testPort->setEditable(true);
        testPort->setValidator(new QIntValidator(1, 65535, testPort));
        row->addWidget(testButton = new Button(Button::Primary, "play", "Test"), 0, Qt::AlignBottom);
        testButton->setObjectName("test");
        c->addLayout(row);
        netResults = new QWidget;
        (new QVBoxLayout(netResults))->setContentsMargins(0, 0, 0, 0);
        c->addWidget(netResults);
        l->addWidget(card);
        l->addStretch();
        connect(testTo, &QComboBox::currentIndexChanged, this, [this] { suggestPort(); });
        connect(testButton, &QPushButton::clicked, this, [this] { testConnection(); });
        auto *area = new QScrollArea;
        area->setFrameShape(QFrame::NoFrame);
        area->setWidgetResizable(true);
        area->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
        area->setWidget(all);
        return area;
    }

    void copy(const QString &text) {
        QGuiApplication::clipboard()->setText(text);
        good("Copied " + text);
    }

    // ---- networks: what there is ----

    static QString networkOf(const QTreeWidgetItem *row) { return (row->parent() ? row->parent() : row)->text(0); }
    static bool builtIn(const QString &name) { return QStringList{"bridge", "host", "none", "nat", "Default Switch"}.contains(name); }
    // "host", "none" and "container:ID" are no networks one can join or leave.
    static bool ownNetwork(const QJsonObject &c) {
        const QString mode = c["HostConfig"]["NetworkMode"].toString();
        return mode != "host" && mode != "none" && !mode.startsWith("container:");
    }
    static QJsonObject endsOf(const QJsonObject &c) { return c["NetworkSettings"]["Networks"].toObject(); }
    bool canChangeNetworks() const { return os != "windows" || !ownEngine; } // our engine for Windows containers has only one

    QJsonObject network(const QString &name) const {
        for (const QJsonValue n : networkList) if (n["Name"] == name) return n.toObject();
        return {};
    }
    static std::optional<Range> rangeOf(const QJsonObject &net) {
        for (const QJsonValue c : net["IPAM"]["Config"].toArray()) if (const auto r = parseRange(c["Subnet"].toString())) return r;
        return {};
    }
    // Also those that do not run: they still belong to it.
    QList<QJsonObject> membersOf(const QString &net) const {
        QList<QJsonObject> out;
        for (const auto &c : known) if (endsOf(c).contains(net)) out << c;
        std::sort(out.begin(), out.end(), [](const auto &a, const auto &b) { return nameOf(a) < nameOf(b); });
        return out;
    }
    QStringList unusedNetworks() const {
        QStringList out;
        for (const QJsonValue n : networkList) if (const QString name = n["Name"].toString(); !builtIn(name) && n["Ingress"] != true && membersOf(name).isEmpty() && n["Containers"].toObject().isEmpty()) out << name;
        return out;
    }
    static QStringList namesOf(const QList<QJsonObject> &list) {
        QStringList out;
        for (const auto &c : list) out << nameOf(c);
        return out;
    }
    // What the others in a network can call this container. The start of its id works too, but nobody types that.
    static QStringList calledIn(const QJsonObject &c, const QString &net) {
        QStringList out{nameOf(c)};
        for (const QJsonValue a : endsOf(c).value(net)["Aliases"].toArray()) if (!a.toString().isEmpty() && !c["Id"].toString().startsWith(a.toString())) out << a.toString();
        out.removeDuplicates();
        return out;
    }

    void askRoutes(const std::function<void(const QString &)> &done) {
#ifdef Q_OS_LINUX
        QFile f("/proc/net/route");
        done(f.open(QIODevice::ReadOnly) ? QString::fromLatin1(f.readAll()) : QString());
#else
        auto *p = new QProcess(this);
        connect(p, &QProcess::errorOccurred, p, &QObject::deleteLater);
        connect(p, &QProcess::finished, this, [=] { p->deleteLater(); done(QString::fromLocal8Bit(p->readAllStandardOutput())); });
#ifdef Q_OS_WIN
        p->setCreateProcessArgumentsModifier([](QProcess::CreateProcessArguments *a) { a->flags |= CREATE_NO_WINDOW; });
        p->start("route", {"print", "-4"});
#else
        p->start("/usr/sbin/netstat", {"-rn", "-f", "inet"});
#endif
#endif
    }

    // What the lists alone do not say.
    void lookAtNetworks() {
        routes([this](const QString &text) { local = routesIn(text); showFindings(); });
        for (const auto &id : stoppedDetails.keys()) if (!known.contains(id) || isUp(known[id])) stoppedDetails.remove(id);
        for (const auto &c : std::as_const(known)) {
            if (isUp(c)) continue;
            const QString id = c["Id"].toString();
            get("/containers/" + id + "/json", [=, this](const QJsonDocument &d) { stoppedDetails[id] = d.object(); showPorts(); }, [](auto &, int) {});
        }
        get("/_cr8/names", [this](const QJsonDocument &d) { showNames(d); }, [](auto &, int) {});
        showPorts();
    }

    void showNetworks() {
        const auto *was = networks->currentItem();
        const QString before = was && was->isSelected() ? networkOf(was) + '\n' + static_cast<const Row *>(was)->id() : QString();
        const int scroll = networks->verticalScrollBar()->value();
        const QSignalBlocker quiet(networks);
        networks->setSortingEnabled(false);
        networks->clear();
        Row *again = nullptr;
        for (const QJsonValue v : std::as_const(networkList)) {
            const auto net = v.toObject();
            const QString name = net["Name"].toString();
            const auto members = membersOf(name);
            if ((name == "host" || name == "none") && members.isEmpty()) continue; // always there, and nothing to do with them
            const auto range = rangeOf(net);
            auto *row = new Row(networks, {name});
            List::height(row, 60);
            row->setData(0, Qt::UserRole, net["Id"].toString());
            row->setData(0, List::Glyph, "network");
            row->setData(0, List::Pill, int(members.isEmpty() ? Tone::Plain : Tone::Accent));
            const QString project = net["Labels"]["com.docker.compose.project"].toString();
            row->setData(0, List::Sub, name == "bridge" ? "default, without names" : name == "host" ? "this computer's own" : !project.isEmpty() ? "from " + project : net["Driver"].toString());
            if (range) row->number(1, range->text(), range->first);
            const bool closed = net["Internal"].toBool() || name == "none";
            row->setText(2, name == "none" ? "Nothing" : closed ? "Only itself" : "Internet");
            row->setData(2, List::Pill, int(closed ? Tone::Plain : Tone::Good));
            row->number(3, members.isEmpty() ? "None" : QString::number(members.size()), members.size());
            QStringList can;
            if (canChangeNetworks() && name != "host" && name != "none") {
                if (!builtIn(name)) can << "trash|Delete";
                if (!builtIn(name) && os != "windows") can << "rename|Change addresses";
                can << "plus|Connect containers";
            }
            row->setData(4, List::Buttons, can);
            if (before == name + '\n' + row->id()) again = row;
            for (const auto &c : members) {
                const auto end = endsOf(c).value(name);
                auto *child = new Row(row, {nameOf(c)});
                List::height(child, 48);
                child->setData(0, Qt::UserRole, c["Id"].toString());
                const auto called = calledIn(c, name).mid(1);
                child->setData(0, List::Sub, builtIn(name) || called.isEmpty() ? c["Image"].toString() : "also called " + called.join(", "));
                const QString ip = isUp(c) ? end["IPAddress"].toString() : QString();
                child->number(1, !ip.isEmpty() ? ip : isUp(c) ? "" : "Not running", parseAddress(ip).value_or(0));
                QStringList can;
                if (!ip.isEmpty()) can << "copy|Copy address, which works between containers";
                if (canChangeNetworks() && ownNetwork(c)) can << "close|Disconnect";
                child->setData(4, List::Buttons, can);
                if (before == name + '\n' + child->id()) again = child;
            }
            row->setExpanded(!folded.contains(name));
        }
        networks->setSortingEnabled(true);
        if (again) networks->setCurrentItem(again);
        networks->doItemsLayout();
        networks->verticalScrollBar()->setValue(scroll);
        emit networks->itemSelectionChanged(); // blocked above, but the menu follows it
        nav[Networks]->setNote(networkList.isEmpty() ? QString() : QString::number(networks->topLevelItemCount()));
        showPorts();
    }

    void dressNetworkTools() {
        const int view = netViews->currentIndex();
        const auto unused = unusedNetworks();
        netNew->setVisible(view == 0 && canChangeNetworks());
        netClean->setVisible(view == 0 && !unused.isEmpty());
        if (filters[Networks]) filters[Networks]->setVisible(view != 3);
    }

    void filterNetworks() {
        const QString want = filters[Networks]->text().trimmed();
        for (int i = 0; i < networks->topLevelItemCount(); i++) {
            auto *net = networks->topLevelItem(i);
            const bool all = net->text(0).contains(want, Qt::CaseInsensitive);
            bool any = all;
            for (int k = 0; k < net->childCount(); k++) {
                const bool is = all || (net->child(k)->text(0) + ' ' + net->child(k)->text(1)).contains(want, Qt::CaseInsensitive);
                net->child(k)->setHidden(!is);
                any |= is;
            }
            net->setHidden(!any);
        }
        for (int i = 0; i < ports->topLevelItemCount(); i++) {
            auto *p = ports->topLevelItem(i);
            p->setHidden(!(p->text(0) + ' ' + p->text(1) + ' ' + p->text(2)).contains(want, Qt::CaseInsensitive));
        }
        for (int i = 0; i < names->topLevelItemCount(); i++) names->topLevelItem(i)->setHidden(!(names->topLevelItem(i)->text(0) + ' ' + names->topLevelItem(i)->text(1)).contains(want, Qt::CaseInsensitive));
    }

    // ---- networks: ports ----

    static bool everyone(const QString &ip) { return ip.isEmpty() || ip == "0.0.0.0" || ip == "::"; }

    struct Published {
        QString id, name, ip, inside; // inside is like 80/tcp
        int here;
        bool up;
    };
    QList<Published> published() const {
        QList<Published> out;
        QSet<QString> seen; // Docker lists IPv4 and IPv6 apart
        const auto add = [&](const Published &p) {
            const QString key = p.id + p.inside + QString::number(p.here) + (everyone(p.ip) ? QString() : p.ip);
            if (p.here && !seen.contains(key)) seen << key, out << p;
        };
        for (const auto &c : known) {
            const QString id = c["Id"].toString();
            if (isUp(c)) {
                for (const QJsonValue p : c["Ports"].toArray()) add({id, nameOf(c), p["IP"].toString(), QString("%1/%2").arg(p["PrivatePort"].toInt()).arg(p["Type"].toString()), p["PublicPort"].toInt(), true});
                continue;
            }
            const auto wanted = stoppedDetails.value(id).value("HostConfig")["PortBindings"].toObject();
            for (auto it = wanted.begin(); it != wanted.end(); ++it) {
                for (const QJsonValue b : it.value().toArray()) add({id, nameOf(c), b["HostIp"].toString(), it.key(), b["HostPort"].toString().toInt(), false});
            }
        }
        return out;
    }

    void showPorts() {
        const auto all = published();
        QJsonArray list;
        for (qsizetype i = 0; i < all.size(); i++) list << QJsonObject{{"n", i}};
        fill(ports, list, [&](const QJsonObject &o) {
            const auto &p = all[o["n"].toInt()];
            const bool udp = p.inside.endsWith("/udp"), open = everyone(p.ip);
            const auto taken = std::find_if(all.begin(), all.end(), [&](const Published &x) { return x.up && !p.up && x.here == p.here && x.inside.section('/', 1) == p.inside.section('/', 1) && (open || everyone(x.ip) || x.ip == p.ip); });
            auto *row = new Row;
            List::height(row, 48);
            row->number(0, QString::number(p.here) + (udp ? "/udp" : ""), p.here);
            row->setData(0, Qt::UserRole, p.id);
            row->number(1, p.inside, p.inside.section('/', 0, 0).toInt());
            row->setText(2, p.name);
            row->setText(3, taken != all.end() ? "Taken by " + taken->name : !p.up ? "Not running" : open ? "Every computer" : p.ip.startsWith("127.") || p.ip == "::1" ? "This computer" : p.ip);
            row->setData(3, List::Pill, int(taken != all.end() ? Tone::Bad : !p.up ? Tone::Plain : open ? Tone::Wait : Tone::Good));
            QStringList can;
            if (!p.up) can << "search|What uses this port?";
            if (ownEngine) can << "rename|Change ports" << (open ? "lock|Only for this computer" : "network|Open to other computers");
            if (p.up && !udp) can << "globe|Open in browser";
            row->setData(4, List::Buttons, can);
            return row;
        });
        shelves[Networks]->setCurrentIndex(all.isEmpty());
        const auto open = std::count_if(all.begin(), all.end(), [](const Published &p) { return p.up && everyone(p.ip); });
        const QStringList about{networkList.isEmpty() ? QString() : plural(networks->topLevelItemCount(), "network"), open ? plural(open, "port") + " open to every computer" : QString()};
        subtitle[Networks]->setText(about.join(open && !about[0].isEmpty() ? ", " : "") + ' ');
        dressNetworkTools();
        fillTester();
        showFindings();
        filterNetworks();
    }

    void askPort(const QString &port) {
        if (port.isEmpty()) return portField->setFocus();
        portField->setText(port);
        portAnswer->setText("Looking");
        runner({"doctor", port}, [=, this](bool ok, const QByteArray &out) { if (portField->text() == port) portAnswer->setText(ok ? QString::fromUtf8(out).trimmed() : lastWords(out)); });
    }

    // Who can connect to a published port. The rest of the container's settings stay.
    void setOpen(const QString &id, const QString &inside, bool open) {
        get("/containers/" + id + "/json", [=, this](const QJsonDocument &d) {
            auto all = d["HostConfig"]["PortBindings"].toObject();
            QJsonArray list;
            for (const QJsonValue v : all[inside].toArray()) {
                auto b = v.toObject();
                b["HostIp"] = open ? "" : "127.0.0.1";
                if (!list.contains(b)) list << b;
            }
            const QString name = d["Name"].toString().mid(1);
            if (list.isEmpty()) return warn(name + " gets a new port at every start. Press Change ports to give it one of its own."); // from -P
            all[inside] = list;
            const QString project = d["Config"]["Labels"].toObject().value("com.docker.compose.project").toString(), port = list.first().toObject()["HostPort"].toString();
            const QString what = open ? "Anyone in the same network as this computer can then connect to it." : "Other computers cannot connect to it any more. This computer and other containers still can.";
            if (!sure(open ? "Open port " + port + " to other computers?" : "Keep port " + port + " to this computer?",
                    what + (d["State"]["Running"].toBool() ? "\n\n" + name + " is stopped and started again for this." : "") + (project.isEmpty() ? "" : "\n\nWhen the compose file of " + project + " changes, what that file says counts again. To keep it, write " + (open ? "" : "127.0.0.1:") + port + ":" + inside.section('/', 0, 0) + " there."), open ? "Open it" : "Only this computer")) return;
            toast->say("Changing " + name, Tone::Plain, 0);
            inTurn({{"POST", "/_cr8/containers/" + id + "/edit", {{"PortBindings", all}}}}, open ? "Port " + port + " is open to other computers" : "Only this computer reaches port " + port);
        });
    }

    // ---- networks: changing them ----

    struct Step {
        QByteArray method;
        QString path;
        QJsonObject body;
    };
    // One call after the other, until one fails.
    void inTurn(QList<Step> steps, const QString &success) {
        if (steps.isEmpty()) return good(success), refresh();
        const auto s = steps.takeFirst();
        call(s.method, s.path, s.body.isEmpty() ? QByteArray() : QJsonDocument(s.body).toJson(QJsonDocument::Compact), [=, this](auto &) { inTurn(steps, success); }, [this](const QString &e, int) { warn(e); refresh(); });
    }
    static Step joinStep(const QString &net, const QString &id, const QJsonObject &end = {}) { return {"POST", "/networks/" + enc(net) + "/connect", {{"Container", id}, {"EndpointConfig", end}}}; }
    static Step leaveStep(const QString &net, const QString &id) { return {"POST", "/networks/" + enc(net) + "/disconnect", {{"Container", id}, {"Force", true}}}; }

    // The frame of the two dialogs: fields, a line for what is wrong, and the buttons.
    struct Ask {
        QDialog *d;
        QVBoxLayout *l;
        QLabel *wrong;
        Button *yes;
    };
    Ask ask(const char *name, const QString &title, const QString &button) {
        auto *d = new QDialog(this);
        d->setObjectName(name);
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle(title);
        auto *all = new QVBoxLayout(d);
        all->setContentsMargins(24, 20, 24, 20);
        all->setSpacing(6);
        all->setSizeConstraint(QLayout::SetFixedSize);
        auto *l = new QVBoxLayout;
        l->setSpacing(6);
        all->addLayout(l);
        auto *wrong = words({});
        wrong->setMinimumWidth(440);
        wrong->setMaximumWidth(440);
        wrong->setStyleSheet("color: " + Colors::now().red.name());
        wrong->hide();
        all->addWidget(wrong);
        auto *no = new Button(Button::Plain, {}, "Cancel"), *yes = new Button(Button::Primary, "check", button);
        no->setAutoDefault(false);
        yes->setDefault(true);
        connect(no, &QPushButton::clicked, d, &QDialog::reject);
        auto *foot = new QHBoxLayout;
        foot->addStretch();
        foot->addWidget(no);
        foot->addWidget(yes);
        all->addSpacing(10);
        all->addLayout(foot);
        return {d, l, wrong, yes};
    }
    static void titled(QVBoxLayout *l, const QString &title, const QString &about, QWidget *field) {
        auto *t = label(title, 1, QFont::DemiBold);
        t->setBuddy(field);
        l->addSpacing(6);
        l->addWidget(t);
        if (!about.isEmpty()) {
            auto *a = words(about, true);
            a->setFixedWidth(440);
            l->addWidget(a);
        }
        l->addWidget(field);
    }

    // Containers with a tick each. Returns the ids of those that are ticked.
    std::function<QStringList()> pickContainers(QVBoxLayout *l, const QString &title, const QString &notIn, const QStringList &ticked, const std::function<void()> &changed = {}) {
        auto *w = new QWidget;
        auto *all = new QVBoxLayout(w);
        all->setContentsMargins(0, 0, 0, 0);
        all->setSpacing(2);
        QList<std::pair<QString, QString>> list;
        for (const auto &c : std::as_const(known)) if (ownNetwork(c) && (notIn.isEmpty() || !endsOf(c).contains(notIn))) list << std::pair(nameOf(c), c["Id"].toString());
        std::sort(list.begin(), list.end());
        auto ticks = std::make_shared<QList<std::pair<QPointer<Tick>, QString>>>();
        for (const auto &[name, id] : std::as_const(list)) {
            auto *t = new Tick(name);
            t->setChecked(ticked.contains(id));
            if (changed) connect(t, &QCheckBox::toggled, w, changed);
            *ticks << std::pair(QPointer(t), id);
            all->addWidget(t);
        }
        if (list.isEmpty()) all->addWidget(label("There are no others", 1, QFont::Normal, true));
        auto *area = new Fitted(w);
        area->setMaximumHeight(210);
        area->setFixedHeight(qMin(210, w->sizeHint().height()));
        titled(l, title, {}, area);
        return [ticks] {
            QStringList out;
            for (const auto &[t, id] : *ticks) if (t && t->isChecked()) out << id;
            return out;
        };
    }

    // Everything that is in use, by networks or by this computer.
    QList<Range> usedRanges(const QString &except = {}) const {
        auto out = local;
        for (const QJsonValue n : networkList) if (const auto r = rangeOf(n.toObject()); r && n["Name"] != except) out << *r;
        return out;
    }
    // What is wrong with a range someone typed. Empty: nothing.
    QString rangeProblem(const QString &text, const QString &except = {}) const {
        const auto r = parseRange(text);
        if (!r || r->size < 8 || r->size > 30) return "Write addresses like 10.50.0.0/24. The number at the end is from 8 to 30, and a smaller one means more addresses.";
        for (const QJsonValue n : networkList) if (const auto o = rangeOf(n.toObject()); o && n["Name"] != except && o->overlaps(*r)) return QString("The network %1 already uses %2.").arg(n["Name"].toString(), o->text());
        for (const auto &o : local) if (o.overlaps(*r)) return QString("This computer already uses %1, at %2.").arg(o.text(), o.from);
        return {};
    }

    void networkDialog(const QStringList &ticked = {}) {
        if (findChild<QDialog *>("network")) return;
        const auto a = ask("network", "New network", "Create");
        auto *name = new QLineEdit, *range = new QLineEdit;
        name->setObjectName("name"), range->setObjectName("range");
        name->setPlaceholderText("Like shop");
        const QString free = freeRange(usedRanges());
        range->setPlaceholderText(free.isEmpty() ? "Like 10.50.0.0/24" : "Chosen for you, like " + free);
        titled(a.l, "Name", "Containers in it find each other by their names.", name);
        titled(a.l, "Addresses", {}, range);
        auto *closed = new Tick("Keep it apart from the internet and from other computers");
        a.l->addWidget(closed);
        const auto picked = pickContainers(a.l, "Containers", {}, ticked);
        connect(a.yes, &QPushButton::clicked, a.d, [=, this] {
            const auto say = [=](const QString &t) { a.wrong->setText(t), a.wrong->show(); };
            const QString called = name->text().trimmed(), typed = range->text().trimmed();
            static const QRegularExpression form("^[A-Za-z0-9][A-Za-z0-9_.-]*$");
            if (!form.match(called).hasMatch()) return say("The name may have letters, numbers and . _ - and starts with a letter or number.");
            if (!typed.isEmpty()) if (const QString p = rangeProblem(typed); !p.isEmpty()) return say(p);
            // The engine cannot see everything: on a Mac it is in a machine of its own, and knows nothing of the Mac's VPN.
            QList<Range> theirs;
            for (const QJsonValue n : std::as_const(networkList)) if (const auto r = rangeOf(n.toObject())) theirs << *r;
            const QString best = freeRange(usedRanges()), subnet = !typed.isEmpty() ? typed : best != freeRange(theirs) ? best : QString();
            QJsonObject body{{"Name", called}, {"Driver", os == "windows" ? "nat" : "bridge"}, {"Internal", closed->isChecked()}, {"CheckDuplicate", true}};
            if (!subnet.isEmpty()) body["IPAM"] = QJsonObject{{"Driver", "default"}, {"Config", QJsonArray{QJsonObject{{"Subnet", subnet}}}}};
            QList<Step> joins;
            for (const auto &id : picked()) joins << joinStep(called, id);
            a.yes->setEnabled(false);
            call("POST", "/networks/create", QJsonDocument(body).toJson(QJsonDocument::Compact), [=, this, d = QPointer(a.d)](auto &) {
                if (d) d->accept();
                inTurn(joins, "Created the network " + called + (joins.isEmpty() ? QString() : " with " + plural(joins.size(), "container")));
            }, [=, this, d = QPointer(a.d)](const QString &e, int) { d ? (a.yes->setEnabled(true), say(e)) : warn(e); });
        });
        name->setFocus();
        a.d->open();
    }

    void connectDialog(const QString &net, const QStringList &ticked = {}) {
        if (findChild<QDialog *>("connect-network")) return;
        const auto a = ask("connect-network", "Connect to " + net, "Connect");
        auto *names = new QLineEdit, *address = new QLineEdit;
        names->setObjectName("aliases"), address->setObjectName("address");
        names->setPlaceholderText("Optional, like db");
        const auto range = rangeOf(network(net));
        address->setPlaceholderText("Optional" + (range ? ", in " + range->text() : QString()));
        auto picked = std::make_shared<std::function<QStringList()>>();
        // Both belong to one container.
        const auto check = [=] {
            const auto n = (*picked)().size();
            a.yes->setEnabled(n);
            names->setEnabled(n == 1), address->setEnabled(n == 1);
        };
        *picked = pickContainers(a.l, "Containers", net, ticked, check);
        if (!builtIn(net)) titled(a.l, "Other names", "The others in this network can use these as well as its own name.", names);
        else names->setParent(a.d), names->hide();
        titled(a.l, "Fixed address", "It keeps this one at every start.", address);
        auto *about = words("They stay in their other networks too, and nothing restarts. If compose makes one of them again, it is only in what its file says.", true);
        about->setFixedWidth(440);
        a.l->addWidget(about);
        check();
        connect(a.yes, &QPushButton::clicked, a.d, [=, this] {
            const auto say = [=](const QString &t) { a.wrong->setText(t), a.wrong->show(); };
            const auto ids = (*picked)();
            QJsonObject end;
            if (ids.size() == 1) {
                const auto also = names->text().split(QRegularExpression("[,\\s]+"), Qt::SkipEmptyParts);
                if (!also.isEmpty()) end["Aliases"] = QJsonArray::fromStringList(also);
                if (const QString ip = address->text().trimmed(); !ip.isEmpty()) {
                    const auto parsed = parseAddress(ip);
                    if (!parsed || (range && !range->overlaps({*parsed, 32, {}}))) return say(ip + " is not an address in this network" + (range ? ", which has " + range->text() : QString()) + ".");
                    end["IPAMConfig"] = QJsonObject{{"IPv4Address", ip}};
                }
            }
            QList<Step> steps;
            for (const auto &id : ids) steps << joinStep(net, id, end);
            a.d->accept();
            inTurn(steps, "Connected " + (ids.size() == 1 ? nameOf(known.value(ids[0])) : plural(ids.size(), "container")) + " to " + net);
        });
        a.d->open();
    }

    void disconnect(const QString &net, const QString &id) {
        const auto c = known.value(id);
        QStringList about{"The other containers in " + net + " cannot reach it any more, and it cannot reach them."};
        if (endsOf(c).size() == 1) about << "It is in no other network, so it is cut off from everything, also from the internet.";
        else if (isUp(c) && !webPorts({c}).isEmpty()) about << "If its published ports stop answering, restart it: they lead to its address in one of its networks.";
        if (!projectOf(c).isEmpty()) about << "Its compose file connects it again when " + projectOf(c) + " is made again.";
        if (sure("Disconnect " + nameOf(c) + " from " + net + "?", about.join("\n\n"), "Disconnect")) inTurn({leaveStep(net, id)}, "Disconnected " + nameOf(c) + " from " + net);
    }

    // Docker refuses while containers are in it, and does not say how to go on. Here they are disconnected first.
    void removeNetworks(const QStringList &names) {
        if (names.isEmpty()) return;
        QList<Step> steps;
        QStringList inside, alone;
        bool leads = false;
        for (const auto &net : names) {
            for (const auto &c : membersOf(net)) {
                inside << nameOf(c);
                if (endsOf(c).size() == 1) alone << nameOf(c);
                else leads |= isUp(c) && !webPorts({c}).isEmpty();
                steps << leaveStep(net, c["Id"].toString());
            }
            steps << Step{"DELETE", "/networks/" + enc(net), {}};
        }
        QStringList about;
        if (names.size() > 1) about << names.join(", ");
        about << (inside.isEmpty() ? "No container uses " + QString(names.size() == 1 ? "it" : "them") + ". Compose makes the networks of a project again when it starts." : "These are disconnected first: " + inside.join(", ") + ".");
        if (!alone.isEmpty()) about << "In no other network, and then cut off from everything: " + alone.join(", ") + ".";
        if (leads) about << "If published ports stop answering, restart their container: they lead to its address in one of its networks.";
        const QString what = names.size() == 1 ? names.first() : plural(names.size(), "network");
        if (sure("Delete " + what + "?", about.join("\n\n"), inside.isEmpty() ? "Delete" : "Disconnect and delete")) inTurn(steps, "Deleted " + what);
    }

    // To get out of the way of a VPN, for example. The service does it, also when this window closes meanwhile.
    void moveNetwork(const QString &net) {
        if (findChild<QDialog *>("move-network")) return;
        const auto a = ask("move-network", "Change the addresses of " + net, "Change");
        auto *range = new QLineEdit(freeRange(usedRanges()));
        range->setObjectName("range");
        titled(a.l, "Addresses", "This range is free, here and in the networks this computer is connected to.", range);
        QStringList running;
        for (const auto &c : membersOf(net)) if (isUp(c)) running << nameOf(c);
        const QString project = network(net).value("Labels")["com.docker.compose.project"].toString();
        auto *about = words((running.isEmpty() ? "No running container is in it, so nothing is interrupted." : "These are stopped and started again: " + running.join(", ") + ".")
            + (project.isEmpty() ? "" : " After compose down, " + project + " gets another range. To keep this one, write it into the compose file under networks, ipam."), true);
        about->setFixedWidth(440);
        a.l->addSpacing(4);
        a.l->addWidget(about);
        connect(a.yes, &QPushButton::clicked, a.d, [=, this] {
            const auto say = [=](const QString &t) { a.wrong->setText(t), a.wrong->show(); };
            const QString typed = range->text().trimmed();
            if (const QString p = rangeProblem(typed); !p.isEmpty()) return say(p);
            a.yes->setEnabled(false);
            a.yes->become(Button::Primary, "restart", "Changing");
            call("POST", "/_cr8/networks/move?name=" + enc(net) + "&subnet=" + enc(typed), {}, [=, this, d = QPointer(a.d)](auto &) {
                if (d) d->accept();
                good(net + " now has " + typed);
                refresh();
            }, [=, this, d = QPointer(a.d)](const QString &e, int) {
                refresh();
                if (!d) return warn(e);
                a.yes->setEnabled(true);
                a.yes->become(Button::Primary, "check", "Change");
                say(e);
            });
        });
        a.d->open();
    }

    // ---- networks: what is wrong ----

    QList<Finding> findings() const {
        QList<Finding> out;
        auto *me = const_cast<Window *>(this);
        for (const QJsonValue v : networkList) {
            const QString net = v["Name"].toString();
            const auto range = rangeOf(v.toObject());
            if (!range || membersOf(net).isEmpty()) continue;
            const Range *clash = nullptr;
            for (const auto &r : local) if (r.overlaps(*range) && (!clash || (clash->size == 32 && r.size < 32))) clash = &r;
            if (!clash) continue;
            const bool fixed = builtIn(net);
            out << Finding{Tone::Bad, QString("%1 has the same addresses as a network of this computer: %2 is also at %3, which can be your Wi-Fi or a VPN. Containers in it cannot reach anything there.").arg(net, clash->text(), clash->from) + (fixed ? " This one is always there and cannot change, so put its containers into a network of their own." : ""),
                fixed ? "New network" : "Change addresses", [=] { fixed ? me->networkDialog() : me->moveNetwork(net); }};
        }
        for (const auto &c : known) {
            const auto ends = endsOf(c);
            for (auto it = ends.begin(); it != ends.end() && !networkList.isEmpty(); ++it) {
                if (isUp(c) || !ownNetwork(c) || !network(it.key()).isEmpty()) continue;
                const QString net = it.key();
                out << Finding{Tone::Bad, QString("%1 cannot start, because its network %2 was deleted.").arg(nameOf(c), net), ownEngine ? "Create it again" : QString(), [=] { me->inTurn({{"POST", "/networks/create", {{"Name", net}}}}, "Created the network " + net); }};
            }
        }
        // Usually without a good password, and found by strangers within hours when a computer is on the internet.
        static const QHash<int, QString> guarded{{5432, "PostgreSQL"}, {3306, "MySQL"}, {27017, "MongoDB"}, {6379, "Redis"}, {9200, "Elasticsearch"}, {1433, "SQL Server"}, {11211, "Memcached"}, {5984, "CouchDB"}, {8086, "InfluxDB"}, {2375, "Docker"}, {5672, "RabbitMQ"}, {9042, "Cassandra"}, {2379, "etcd"}};
        for (const auto &p : published()) {
            const auto what = guarded.value(p.inside.section('/', 0, 0).toInt());
            if (!p.up || !everyone(p.ip) || what.isEmpty() || p.inside.endsWith("/udp")) continue;
            out << Finding{Tone::Wait, QString("Other computers can connect to %1, which looks like %2, at port %3. Containers do not need that to reach it.").arg(p.name, what).arg(p.here), ownEngine ? "Only this computer" : QString(), [=] { me->setOpen(p.id, p.inside, false); }};
        }
        QStringList nameless, ids;
        for (const auto &c : membersOf("bridge")) if (isUp(c) && endsOf(c).size() == 1) nameless << nameOf(c), ids << c["Id"].toString();
        if (nameless.size() > 1) out << Finding{Tone::Plain, nameless.join(", ") + " are only in the default network, where containers cannot find each other by name. In a network of their own they can.", "New network", [=] { me->networkDialog(ids); }};
        return out;
    }

    static void clear(QLayout *l) {
        while (auto *i = l->takeAt(0)) {
            if (auto *w = i->widget()) w->hide(), w->deleteLater();
            delete i;
        }
    }
    // A sign, what it is about, and maybe a button that does something about it.
    QWidget *findingRow(const Finding &f) {
        auto *w = new QWidget;
        auto *l = new QHBoxLayout(w);
        l->setContentsMargins(0, 2, 0, 2);
        l->setSpacing(10);
        auto *sign = new QLabel;
        QPixmap image(QSize(20, 20) * 2);
        image.fill(Qt::transparent);
        QPainter p(&image);
        drawIcon(&p, f.tone == Tone::Good ? "check" : f.tone == Tone::Plain ? "help" : "warning", image.rect(), Colors::now().of(f.tone));
        p.end();
        image.setDevicePixelRatio(2);
        sign->setPixmap(image);
        l->addWidget(sign);
        l->addWidget(words(f.text), 1);
        if (!f.button.isEmpty()) {
            auto *b = new Button(Button::Plain, {}, f.button);
            connect(b, &QPushButton::clicked, this, f.fix);
            l->addWidget(b);
        }
        return w;
    }

    void showFindings() {
        const auto all = findings();
        QString now = Colors::now().text.name();
        for (const auto &f : all) now += '\n' + f.text + f.button;
        const auto real = std::count_if(all.begin(), all.end(), [](const Finding &f) { return f.tone != Tone::Plain; });
        netSegments[3]->setText(real ? QString("Check (%1)").arg(real) : "Check");
        netSegments[3]->updateGeometry();
        if (now == findingsShown) return; // nothing moves under someone's pointer
        findingsShown = now;
        auto *l = netFindings->layout();
        clear(l);
        for (const auto &f : all) l->addWidget(findingRow(f));
        if (all.isEmpty()) l->addWidget(findingRow({Tone::Good, "Nothing is wrong with the networks: no range is used twice, and no database is open to other computers.", {}, {}}));
    }

    // ---- networks: testing a connection ----

    void fillTester() {
        tester->setVisible(os != "windows"); // it needs what Linux containers have
        QList<std::pair<QString, QString>> up;
        for (const auto &c : std::as_const(known)) if (c["State"] == "running") up << std::pair(nameOf(c), c["Id"].toString());
        std::sort(up.begin(), up.end());
        const auto set = [](QComboBox *box, const QList<std::pair<QString, QString>> &list) {
            if (box->view()->isVisible()) return;
            QStringList have, want;
            for (int i = 0; i < box->count(); i++) have << box->itemText(i) + box->itemData(i).toString();
            for (const auto &[name, id] : list) want << name + id;
            if (have == want) return;
            const auto was = box->currentData();
            const QSignalBlocker quiet(box);
            box->clear();
            for (const auto &[name, id] : list) box->addItem(name, id);
            box->setCurrentIndex(qMax(0, box->findData(was)));
        };
        const bool first = testTo->count() == 0;
        set(testFrom, up);
        set(testTo, up + QList<std::pair<QString, QString>>{{"The internet", "internet"}, {"This computer", "host"}});
        if (first && up.size() > 1) testTo->setCurrentIndex(1);
        if (first) suggestPort();
        testButton->setEnabled(!up.isEmpty());
    }

    void suggestPort() {
        const QString to = testTo->currentData().toString();
        QStringList ports;
        for (const QJsonValue p : known.value(to)["Ports"].toArray()) if (p["Type"] == "tcp" && p["PrivatePort"].toInt()) ports << QString::number(p["PrivatePort"].toInt());
        ports.removeDuplicates();
        testPort->clear();
        testPort->addItems(to == "internet" ? QStringList{"443"} : ports);
        testPort->setCurrentIndex(testPort->count() ? 0 : -1);
    }

    void showResults(const QList<Finding> &all) {
        clear(netResults->layout());
        for (const auto &f : all) netResults->layout()->addWidget(findingRow(f));
    }

    // Finds out what the settings say, then what listens in the other container, and then really connects.
    void testConnection() {
        const int asked = ++testsAsked;
        const auto from = known.value(testFrom->currentData().toString());
        const QString to = testTo->currentData().toString(), a = nameOf(from), port = testPort->currentText().trimmed();
        const auto fail = [this](const QString &text, const QString &button = {}, std::function<void()> fix = {}) { showResults({{Tone::Bad, text, button, fix}}); };
        if (from.isEmpty()) return;
        if (port.isEmpty()) return testPort->setFocus(), fail("Which port? The one the program uses inside its container, not the published one.");
        const auto mine = endsOf(from);
        if (from["HostConfig"]["NetworkMode"] == "none" || (mine.isEmpty() && ownNetwork(from))) return fail(a + " is in no network, so it reaches nothing.", ownNetwork(from) ? "New network" : QString(), [=, this] { networkDialog({from["Id"].toString()}); });
        QList<Finding> found;
        const auto later = [=, this] { return asked == testsAsked; };
        const auto start = [=, this](const QString &host, const QList<Finding> &before, const QString &hint) {
            probe(from["Id"].toString(), host, port, [=, this](const QString &said) {
                if (!later()) return;
                auto all = before;
                const bool open = said.contains("open"), shut = said.contains("shut"), nameless = said.contains("nameless");
                if (open) all << Finding{Tone::Good, QString("It works: %1 reaches %2:%3.").arg(a, host, port), "Copy", [=, this] { copy(host + ':' + port); }};
                else if (nameless) all << Finding{Tone::Bad, QString("%1 cannot find out the address of %2.").arg(a, host) + (to == "internet" ? " Its DNS server does not answer. A VPN or company network can be the reason: run the container with --dns and the server they use." : ""), {}, {}};
                else if (shut) all << Finding{Tone::Bad, QString("%1 knows where %2 is, but nothing answers at port %3.").arg(a, host, port) + hint, {}, {}};
                else all << Finding{Tone::Plain, a + " has no program that could try it (bash, curl or nc), so this is only what the settings say.", {}, {}};
                showResults(all);
            });
        };
        showResults({{Tone::Plain, "Trying", {}, {}}});
        if (to == "internet") {
            bool closed = !mine.isEmpty();
            for (const auto &net : mine.keys()) closed &= network(net)["Internal"].toBool();
            if (closed && ownNetwork(from)) return fail(a + " is only in networks that are kept apart from the internet: " + mine.keys().join(", ") + ".", "New network", [=, this] { networkDialog({from["Id"].toString()}); });
            return start("example.com", {}, " A firewall or VPN can be in the way.");
        }
        if (to == "host") return start("host.docker.internal", {}, " In a container, localhost is the container itself, so this name is right. But the program on this computer has to listen on every address (0.0.0.0), not only on 127.0.0.1.");

        const auto other = known.value(to);
        const QString b = nameOf(other);
        if (other.isEmpty()) return fail("It does not run any more.");
        if (from["Id"] == other["Id"]) return start("localhost", {}, " Nothing listens there.");
        const QString around = other["HostConfig"]["NetworkMode"].toString();
        if (around == "host") return start("host.docker.internal", {{Tone::Plain, b + " uses this computer's own network, so its name there is host.docker.internal.", {}, {}}}, {});
        const auto theirs = endsOf(other);
        QStringList common;
        for (const auto &net : mine.keys()) if (theirs.contains(net)) common << net;
        std::stable_sort(common.begin(), common.end(), [](const QString &x, const QString &y) { return !builtIn(x) && builtIn(y); });
        if (common.isEmpty()) {
            QString net; // one that can be joined, and better not the default one
            for (const auto &n : theirs.keys()) if (net.isEmpty() || builtIn(net)) net = n;
            const bool can = !net.isEmpty() && ownNetwork(from) && ownNetwork(other);
            if (!can) return fail(QString("%1 and %2 have no network in common, so they cannot reach each other.").arg(a, b));
            if (builtIn(net)) return fail(QString("%1 and %2 have no network in common, so they cannot reach each other.").arg(a, b), "New network", [=, this] { networkDialog({from["Id"].toString(), to}); });
            return fail(QString("%1 and %2 have no network in common, so they cannot reach each other.").arg(a, b), "Connect " + a + " to " + net, [=, this] { inTurn({joinStep(net, from["Id"].toString())}, "Connected " + a + " to " + net + ". Test it again."); });
        }
        const QString net = common.first();
        QString host = calledIn(other, net).value(1, b); // the short name from a compose file, if it has one
        if (builtIn(net)) {
            host = theirs.value(net)["IPAddress"].toString();
            found << Finding{Tone::Wait, QString("They only share the default network, where names do not work. %1 has to use the address %2, which can change at the next start.").arg(a, host), "New network", [=, this] { networkDialog({from["Id"].toString(), to}); }};
        } else found << Finding{Tone::Good, QString("Both are in %1, where %2 is called %3.").arg(net, b, host), {}, {}};
        runner({"exec", to, "sh", "-c", "cat /proc/net/tcp /proc/net/tcp6 2>/dev/null; true"}, [=, this](bool ok, const QByteArray &out) {
            if (!later()) return;
            auto all = found;
            const auto heard = listenersIn(QString::fromUtf8(out));
            const int n = port.toInt();
            if (ok && heard.contains(n) && !heard[n]) {
                all << Finding{Tone::Bad, QString("The program in %1 only listens on 127.0.0.1, which nobody outside its container reaches. Tell it to listen on 0.0.0.0, often with a setting called HOST or --host. Publishing the port does not help either.").arg(b), {}, {}};
                return showResults(all);
            }
            if (ok && !heard.contains(n)) {
                QStringList open;
                for (auto it = heard.begin(); it != heard.end(); ++it) if (it.value()) open << QString::number(it.key());
                all << Finding{Tone::Bad, QString("Nothing in %1 listens on port %2.").arg(b, port) + (open.isEmpty() ? " It listens on none: is it still starting?" : " It listens on " + open.join(", ") + ". Between containers the port inside counts, not the published one."), {}, {}};
                return showResults(all);
            }
            start(host, all, " A firewall inside one of the containers can be the reason.");
        });
    }

    // Says "open", "shut", "nameless" when the name leads nowhere, or nothing when the container has no program for it.
    void probe(const QString &id, const QString &host, const QString &port, const std::function<void(const QString &)> &done) {
        static const QString script = R"(if command -v getent >/dev/null 2>&1 && ! getent hosts "$1" >/dev/null 2>&1; then echo nameless; exit; fi
if command -v bash >/dev/null 2>&1 && command -v timeout >/dev/null 2>&1; then
  if timeout 4 bash -c 'exec 3<>"/dev/tcp/$0/$1"' "$1" "$2" >/dev/null 2>&1; then echo open; else echo shut; fi
elif command -v curl >/dev/null 2>&1; then
  curl -s --noproxy '*' --connect-timeout 4 -m 5 -o /dev/null "http://$1:$2"
  case $? in 6) echo nameless;; 7) echo shut;; 28) echo shut;; *) echo open;; esac
elif command -v nc >/dev/null 2>&1; then
  if nc -z -w 4 "$1" "$2" </dev/null >/dev/null 2>&1; then echo open; else echo shut; fi
fi)";
        runner({"exec", id, "sh", "-c", script, "sh", host, port}, [=](bool, const QByteArray &out) { done(QString::fromUtf8(out).trimmed()); });
    }

    // ---- free up space ----

    QWidget *cleanPage() {
        junk = new List({"Name", "Kind", "Last used", "Size"});
        junk->widths({150, 140, 130});
        junk->numbers({3});
        junk->sortByColumn(3, Qt::DescendingOrder);
        junk->setSelectionMode(QAbstractItemView::NoSelection);
        cleanButton = new Button(Button::Danger, "trash", "Delete");
        connect(cleanButton, &QPushButton::clicked, this, [this] { clean(); });
        allButton = new Button(Button::Plain, {}, "Select all");
        connect(allButton, &QPushButton::clicked, this, [this] { tickAll(); });
        connect(junk, &QTreeWidget::itemChanged, this, [this] { countJunk(); });
        shares = new ShareBar;
        auto *bar = new QWidget;
        auto *l = new QVBoxLayout(bar);
        l->setContentsMargins(20, 0, 20, 12);
        l->addWidget(shares);
        l->addWidget(words("Nothing here is used by a running container. Containers, named images and volumes may matter to you, so tick those yourself.", true));
        ages = new QWidget;
        auto *old = new QHBoxLayout(ages);
        old->setContentsMargins(0, 4, 0, 0);
        old->setSpacing(4);
        old->addWidget(label("Tick what was not used for", 1, QFont::Normal, true));
        for (const auto &[text, days] : {std::pair("a week", 7), std::pair("a month", 30), std::pair("three months", 90)}) {
            auto *b = new Button(Button::Plain, {}, text);
            connect(b, &QPushButton::clicked, this, [=, this] { tickOlder(days); });
            old->addWidget(b);
        }
        old->addStretch();
        l->addWidget(ages);
        auto *list = stack({bar, junk});
        auto *top = header(Clean, "Free up space", {allButton, cleanButton});
        auto *page = stack({top, shelve(Clean, list, new Empty("check", "Nothing to delete", "Everything stored here is in use."))});
        shelves[Clean]->addWidget(new Empty("clean", "Adding up sizes", "This can take a moment."));
        shelves[Clean]->setCurrentIndex(2);
        countJunk();
        return page;
    }

    QJsonArray pickedJunk() const {
        QJsonArray out;
        for (int i = 0; i < junk->topLevelItemCount(); i++) {
            auto *row = junk->topLevelItem(i);
            if (row->checkState(0) == Qt::Checked) out << row->data(1, Qt::UserRole).toJsonObject();
        }
        return out;
    }

    // What has no known date keeps its tick, or stays without one.
    void tickOlder(int days) {
        const auto limit = QDateTime::currentSecsSinceEpoch() - days * 86400;
        for (int i = 0; i < junk->topLevelItemCount(); i++) {
            auto *row = junk->topLevelItem(i);
            if (const double used = row->data(1, Qt::UserRole).toJsonObject()["used"].toDouble()) row->setCheckState(0, used <= limit ? Qt::Checked : Qt::Unchecked);
        }
    }

    // Ticks everything, or nothing once everything is ticked.
    void tickAll() {
        const auto to = pickedJunk().size() == junk->topLevelItemCount() ? Qt::Unchecked : Qt::Checked;
        {
            const QSignalBlocker quiet(junk); // count once, not for every row
            for (int i = 0; i < junk->topLevelItemCount(); i++) junk->topLevelItem(i)->setCheckState(0, to);
        }
        countJunk();
    }

    void countJunk() {
        const auto picked = pickedJunk();
        double bytes = 0;
        for (const QJsonValue j : picked) bytes += j["size"].toDouble();
        allButton->setVisible(junk->topLevelItemCount());
        allButton->setText(picked.size() == junk->topLevelItemCount() ? "Select none" : "Select all");
        allButton->updateGeometry();
        cleanButton->setVisible(junk->topLevelItemCount());
        cleanButton->setEnabled(!picked.isEmpty());
        cleanButton->setText(picked.isEmpty() ? "Nothing ticked" : QString("Delete %1, %2").arg(plural(picked.size(), "item"), sizeText(bytes)));
        cleanButton->updateGeometry();
    }

    void showJunk(const QJsonDocument &d) {
        QHash<QString, Qt::CheckState> before; // what someone ticked stays that way
        for (int i = 0; i < junk->topLevelItemCount(); i++) before[static_cast<Row *>(junk->topLevelItem(i))->id()] = junk->topLevelItem(i)->checkState(0);
        const QSignalBlocker quiet(junk);
        QMap<QString, double> kinds;
        double total = 0;
        bool dated = false;
        fill(junk, d.array(), [&](const QJsonObject &j) {
            const QString kind = j["kind"].toString(), name = j["name"].toString(), id = kind + j["id"].toString();
            const double bytes = j["size"].toDouble();
            kinds[kind] += bytes;
            total += bytes;
            auto *row = new Row({name, kind.left(1).toUpper() + kind.mid(1)});
            List::height(row, 44);
            row->setData(0, Qt::UserRole, id);
            row->setData(1, Qt::UserRole, j);
            row->setData(1, List::Pill, int(kind == "volume" || kind == "snapshot" ? Tone::Wait : Tone::Plain));
            const double used = j["used"].toDouble();
            dated |= used > 0;
            row->number(2, used ? ago(QDateTime::currentSecsSinceEpoch() - qint64(used)) : "Not known", used);
            row->number(3, sizeText(bytes), bytes);
            row->setTextAlignment(3, Qt::AlignRight);
            row->setCheckState(0, before.value(id, kind == "build cache" || name == "untagged image" ? Qt::Checked : Qt::Unchecked));
            return row;
        });
        QList<ShareBar::Part> parts;
        for (auto [kind, bytes] : kinds.asKeyValueRange()) parts << ShareBar::Part{kind == "build cache" ? "Build cache" : kind.left(1).toUpper() + kind.mid(1) + "s", bytes};
        std::sort(parts.begin(), parts.end(), [](const auto &a, const auto &b) { return a.value > b.value; });
        shares->set(parts);
        ages->setVisible(dated);
        subtitle[Clean]->setText(parts.isEmpty() ? " " : "Up to " + sizeText(total) + " can go");
        shelves[Clean]->setCurrentIndex(d.array().isEmpty() ? 1 : 0);
        countJunk();
    }

    void clean() {
        const auto picked = pickedJunk();
        QStringList data, inside;
        for (const QJsonValue j : picked) {
            if (j["kind"] == "volume" || j["kind"] == "snapshot") data << j["name"].toString();
            if (j["kind"] == "container") inside << j["name"].toString();
        }
        QStringList about;
        if (!data.isEmpty()) about << "This data is gone for good: " + data.join(", ");
        if (!inside.isEmpty()) about << "Files saved inside these containers are lost: " + inside.join(", ");
        if (about.isEmpty()) about << "Docker downloads or builds these again when it needs them.";
        if (!sure("Delete " + plural(picked.size(), "item") + "?", about.join("\n\n"), "Delete")) return;
        cleanButton->setEnabled(false);
        toast->say("Deleting " + plural(picked.size(), "item"), Tone::Plain, 0);
        call("POST", "/_cr8/junk", QJsonDocument(picked).toJson(), [this](const QJsonDocument &d) {
            const auto problems = d["problems"].toVariant().toStringList();
            const QString freed = "Freed about " + sizeText(d["freed"].toDouble());
            if (problems.isEmpty()) good(freed);
            else warn(freed + ", but not everything could go:\n" + problems.join('\n'));
            refresh();
        }, [this](const QString &e, int) { warn(e); refresh(); });
    }

    // ---- community ----

    QWidget *communityPage() {
        auto *side = new QWidget;
        auto *l = new QVBoxLayout(side);
        l->setContentsMargins(20, 4, 20, 20);
        l->setSpacing(12);
        auto *kinds = new QHBoxLayout;
        kinds->setSpacing(2);
        l->addLayout(kinds);
        letterPages = new QStackedWidget;
        letterPages->setObjectName("letters");
        l->addWidget(letterPages, 1);
        const QString system =
#ifdef Q_OS_WIN
            "Windows";
#elif defined(Q_OS_MACOS)
            "macOS";
#else
            "Linux";
#endif
        const auto kind = [&](const char *glyph, const char *name, const char *file, const char *tag, const char *hint) {
            const int n = int(letters.size());
            auto *b = new Button(Button::Segment, glyph, name);
            b->setChecked(!n);
            connect(b, &QPushButton::clicked, this, [=, this] { letterPages->setCurrentIndex(n); });
            kinds->addWidget(b);
            auto *w = new QWidget;
            auto *form = new QVBoxLayout(w);
            form->setContentsMargins(0, 0, 0, 0);
            form->setSpacing(6);
            auto *title = new QLineEdit;
            title->setPlaceholderText(hint);
            title->setMaxLength(200);
            title->setAccessibleName("Title");
            form->addWidget(label("Title", 1, QFont::Medium));
            form->addWidget(title);
            letterPages->addWidget(w);
            letters << Letter{file, tag, title, {}};
        };
        const auto ask = [&](const char *id, const char *question, bool needed, QWidget *field) {
            auto *form = static_cast<QVBoxLayout *>(letterPages->widget(letterPages->count() - 1)->layout());
            form->addSpacing(6);
            form->addWidget(label(QString(question) + (needed ? "" : "  (optional)"), 1, QFont::Medium));
            const bool large = qobject_cast<QPlainTextEdit *>(field);
            if (large) static_cast<QPlainTextEdit *>(field)->setTabChangesFocus(true), field->setFixedHeight(84);
            field->setAccessibleName(question);
            form->addWidget(field, 0, large || qobject_cast<QLineEdit *>(field) ? Qt::Alignment() : Qt::AlignLeft);
            letters.last().answers << Answer{id, question, needed, field};
        };
        const auto choice = [&](const QStringList &all) {
            auto *c = new QComboBox;
            c->addItems(all);
            c->setCurrentText(system);
            return c;
        };
        const auto text = [] { return new QPlainTextEdit; };
        const auto version = [] { return new QLineEdit(QSysInfo::prettyProductName()); };
        kind("warning", "Report a bug", "bug.yml", "bug", "What does not work, in a few words");
        ask("system", "System", true, choice({"Linux", "Windows", "macOS"}));
        ask("version", "Versions", true, version());
        ask("steps", "What did you do?", true, text());
        ask("result", "What happened, and what did you expect?", true, text());
        ask("logs", "Log of the service", false, text());
        kind("plus", "Suggest a feature", "feature.yml", "enhancement", "Your idea, in a few words");
        ask("problem", "What do you want to do, and what is in the way?", true, text());
        ask("idea", "How could it work?", false, text());
        ask("system", "For which systems?", true, choice({"All", "Linux", "Windows", "macOS"}));
        static_cast<QComboBox *>(letters.last().answers.last().field)->setCurrentIndex(0);
        kind("heart", "Give feedback", "feedback.yml", "feedback", "What it is about");
        ask("text", "What do you want to tell us?", true, text());
        ask("version", "Versions", false, version());
        kind("rename", "Complain", "complaint.yml", "complaint", "What it is about");
        ask("text", "What bothers you?", true, text());
        ask("better", "What would make it right?", false, text());
        ask("version", "Versions", false, version());
        kinds->addStretch();
        for (int i = 0; i < letterPages->count(); i++) static_cast<QVBoxLayout *>(letterPages->widget(i)->layout())->addStretch();

        auto *end = new QHBoxLayout;
        end->addWidget(letterHow = words({}, true), 1);
        letterSeen = new Button(Button::Plain, "github", "See it on GitHub");
        letterSeen->hide();
        connect(letterSeen, &QPushButton::clicked, this, [this] { QDesktopServices::openUrl(QUrl(letterUrl)); });
        end->addWidget(letterSeen);
        letterSend = new Button(Button::Primary, "github", "Send");
        letterSend->setObjectName("send");
        connect(letterSend, &QPushButton::clicked, this, [this] { sendLetter(); });
        end->addWidget(letterSend);
        l->addLayout(end);
        auto *area = new QScrollArea;
        area->setFrameShape(QFrame::NoFrame);
        area->setWidgetResizable(true);
        area->setWidget(side);
        auto *page = stack({header(Community, "Community", {}), area});
        subtitle[Community]->setText("Tell us what is broken, what is missing and what you think. We read all of it.");
        dressLetter();
        return page;
    }

    void dressLetter() {
        const QString user = git["user"].toString(), version = git["version"].toString();
        letterSend->setText(user.isEmpty() ? "Continue on GitHub" : "Send");
        letterSend->updateGeometry();
        letterHow->setText((user.isEmpty() ? "GitHub opens in your browser with everything filled in. You only press the button there." : "This becomes an issue on GitHub, in the name of " + user + ".") + QString(" Everyone can read it, so take out passwords first."));
        if (version.isEmpty()) return;
        for (const auto &one : std::as_const(letters)) for (const auto &a : one.answers) {
            auto *line = qobject_cast<QLineEdit *>(a.field);
            if (line && line->text() == QSysInfo::prettyProductName()) line->setText(line->text() + ", Cr8 " + version);
        }
    }

    // The same issue as a link that fills in GitHub's own form. A link has to be short, so long answers are cut.
    QUrl letterLink(const Letter &one, bool *cut) const {
        for (int most = 100000;; most /= 2) {
            QString link = "https://github.com/Admin-or-Admin/Cr8/issues/new?template=" + one.file + "&title=" + enc(one.title->text().trimmed());
            *cut = false;
            for (const auto &a : one.answers) {
                const QString said = a.text();
                *cut |= said.size() > most;
                if (!said.isEmpty()) link += '&' + a.id + '=' + enc(said.left(most));
            }
            if (link.size() < 7000 || most < 50) return QUrl::fromEncoded(link.toLatin1());
        }
    }

    void sendLetter() {
        const int n = letterPages->currentIndex();
        const auto one = letters[n];
        const auto missing = [this](QWidget *field, const QString &what) {
            field->setFocus(Qt::OtherFocusReason);
            warn("Please fill in: " + what);
        };
        if (one.title->text().trimmed().isEmpty()) return missing(one.title, "Title");
        for (const auto &a : one.answers) if (a.needed && a.text().isEmpty()) return missing(a.field, a.question);
        // Looks like what GitHub makes of its form.
        QStringList body;
        for (const auto &a : one.answers) {
            const QString said = a.text();
            body << "### " + a.question + "\n\n" + (said.isEmpty() ? "_No response_" : a.id == "logs" ? "```text\n" + said + "\n```" : said);
        }
        const QString all = body.join("\n\n");
        const auto open = [=, this](const QString &why) {
            bool cut = false;
            const QUrl link = letterLink(one, &cut);
            if (cut) QGuiApplication::clipboard()->setText(all);
            openLink(link);
            toast->say(why + (cut ? "It is too long for a link, so some of it was cut. All of it is in your clipboard." : "GitHub opens in your browser with everything filled in."), Tone::Plain, 8000);
        };
        if (git["user"].toString().isEmpty()) return open({});
        letterSend->setEnabled(false);
        letterSeen->hide();
        const QJsonObject issue{{"title", one.title->text().trimmed()}, {"body", all}, {"labels", QJsonArray{one.label}}};
        streamer({"github", "report"}, QJsonDocument(issue).toJson(QJsonDocument::Compact), [](auto &) {}, [=, this](bool ok, const QByteArray &out) {
            letterSend->setEnabled(true);
            if (!ok) return open(lastWords(out) + '\n');
            letterUrl = QString::fromUtf8(out).trimmed();
            letterSeen->setVisible(letterUrl.startsWith("https://github.com/"));
            one.title->clear();
            for (const auto &a : one.answers) if (auto *t = qobject_cast<QPlainTextEdit *>(a.field)) t->clear();
            good("Sent. Thank you!");
        });
    }

    // ---- GitHub ----

    // `cr8 github` does the work: it signs in, lists the repositories, and clones, builds and starts one.
    QWidget *gitPage() {
        repos = new List({"Repository", "State", "", "Last push", ""});
        // A list leaves out a button that does not fit, and this one has to be there with large letters too.
        repos->widths({190, qMax(150, repos->fontMetrics().horizontalAdvance("Build and run") + 40), 110, 80});
        repos->sortByColumn(3, Qt::DescendingOrder);
        repos->setSelectionMode(QAbstractItemView::SingleSelection);
        const auto picked = [this] { return repos->selectedItems().isEmpty() ? QString() : static_cast<Row *>(repos->selectedItems().first())->id(); };
        action(repos, "play", "Build and run", [=, this] { if (!picked().isEmpty()) getRepo(picked(), true); });
        action(repos, "save", "Only clone", [=, this] { if (!picked().isEmpty()) getRepo(picked(), false); });
        action(repos, "folder", "Open the folder", [=, this] { if (!picked().isEmpty()) openRepo(picked()); });
        action(repos, "file", "Show how Cr8 builds it", [=, this] { if (!picked().isEmpty()) showWritten(picked()); });
        action(repos, "terminal", "Show what the build said", [=, this] { if (!picked().isEmpty()) showSaid(picked()); });
        repos->hit = [this](Row *row, const QString &what) {
            if (what == "stop") command(repoContainers(row->id(), true), "stop");
            else if (what == "folder") openRepo(row->id());
            else if (what == "save") getRepo(row->id(), false);
            else if (what == "terminal") showSaid(row->id());
            else if (what == "file") showWritten(row->id());
            else if (what.startsWith("link ") && what[5].isDigit()) QDesktopServices::openUrl(QUrl("http://localhost:" + what.mid(5)));
            else if (what.startsWith("link ")) getRepo(row->id(), true);
        };

        auto *link = new Button(Button::Primary, "github", "Connect GitHub");
        link->setObjectName("connect");
        connect(link, &QPushButton::clicked, this, [this] { connectGit(); });
        gitLink = new Empty("github", "Connect GitHub", {}, link);
        gitToken = new Button(Button::Plain, {}, "Use an access token");
        connect(gitToken, &QPushButton::clicked, this, [this] { tokenDialog(); });
        gitCancel = new Button(Button::Plain, {}, "Cancel");
        connect(gitCancel, &QPushButton::clicked, this, [this] {
            if (gitStop) std::exchange(gitStop, {})();
            gitCode.clear();
            dressGit();
        });
        auto *l = static_cast<QVBoxLayout *>(gitLink->layout());
        for (auto *b : {gitToken, gitCancel}) l->insertWidget(l->count() - 1, b, 0, Qt::AlignHCenter);

        auto *more = new Button(Button::Plain, "restart", "Try again");
        connect(more, &QPushButton::clicked, this, [this] { askRepos(); });
        gitWait = new Empty("github", {}, {}, more);

        gitFolder = new Button(Button::Plain, "folder", "Choose a folder");
        connect(gitFolder, &QPushButton::clicked, this, [this] { chooseFolder({}); });
        auto *again = new Button(Button::Ghost, "restart", {}, "Look for new repositories");
        connect(again, &QPushButton::clicked, this, [this] { askRepos(); });
        auto *leave = new Button(Button::Plain, {}, "Disconnect", "Forget the login. What you cloned stays");
        connect(leave, &QPushButton::clicked, this, [this] {
            runner({"github", "logout"}, [this](bool ok, const QByteArray &out) {
                if (!ok) warn(lastWords(out));
                repoList = {};
                askGit();
            });
        });
        gitTools = new QWidget;
        auto *tools = new QHBoxLayout(gitTools);
        tools->setContentsMargins(0, 0, 0, 0);
        for (auto *w : std::initializer_list<QWidget *>{search(GitHub, "Find a repository"), gitFolder, again, leave}) tools->addWidget(w);
        auto *page = stack({header(GitHub, "GitHub", {gitTools}), shelve(GitHub, repos, gitLink)});
        shelves[GitHub]->addWidget(gitWait);
        dressGit();
        return page;
    }

    void askGit(const std::function<void()> &then = {}) {
        runner({"github", "status", "--format", "json"}, [=, this](bool ok, const QByteArray &out) {
            if (!ok) return warn(lastWords(out));
            git = QJsonDocument::fromJson(out).object();
            dressGit();
            showRepos();
            dressLetter();
            if (page == GitHub && !git["user"].toString().isEmpty() && repoList.isEmpty()) askRepos();
            if (then) then();
        });
    }

    void askRepos() {
        if (std::exchange(reposAsked, true)) return;
        gitWait->title->setText("Getting your repositories");
        gitWait->text->setText("This takes a few seconds.");
        gitWait->button->hide();
        gitWait->wait(true);
        if (repoList.isEmpty()) shelves[GitHub]->setCurrentIndex(2), showRepos();
        runner({"github", "repos", "--format", "json"}, [this](bool ok, const QByteArray &out) {
            reposAsked = false;
            gitWait->wait(false);
            if (ok) repoList = QJsonDocument::fromJson(out).array();
            else if (!repoList.isEmpty()) warn(lastWords(out));
            gitWait->title->setText(ok ? "No repositories yet" : "Your repositories could not be read");
            gitWait->text->setText(ok ? "This account has none, and works on nobody else's." : lastWords(out));
            gitWait->button->show();
            dressGit();
            showRepos();
        });
    }

    // Which part of the page is there, and what the invitation to connect says.
    void dressGit() {
        const QString user = git["user"].toString(), folder = git["folder"].toString();
        const bool in = !user.isEmpty(), waits = !gitCode.isEmpty(), browser = git["browser"].toBool(), gh = git["gh"].toBool();
        gitTools->setVisible(in);
        shelves[GitHub]->setCurrentIndex(!in ? 1 : repoList.isEmpty() ? 2 : 0);
        gitFolder->setText(folder.isEmpty() ? "Choose a folder" : QDir(folder).dirName());
        gitFolder->setToolTip(folder.isEmpty() ? "Where your repositories go" : "Your repositories go into " + QDir::toNativeSeparators(folder));
        gitFolder->updateGeometry();
        gitLink->title->setText(waits ? "Type this code on GitHub" : "Connect GitHub");
        gitLink->text->setText(waits ? "This page goes on by itself when GitHub knows the code." : QString("See all your repositories here. One click clones, builds and starts one.") + (!browser && gh ? "\nThe program gh is signed in on this computer already, so its login can be used." : ""));
        gitLink->code->setText(gitCode);
        gitLink->code->setFont(scaled(QFontDatabase::systemFont(QFontDatabase::FixedFont), 1.8, QFont::DemiBold));
        gitLink->code->setVisible(waits);
        gitLink->button->setText(waits ? "Copy the code and open GitHub" : browser || !gh ? "Connect GitHub" : "Connect with the login of gh");
        gitLink->button->updateGeometry();
        gitToken->setVisible(!waits && (browser || gh)); // otherwise the large button does this
        gitCancel->setVisible(waits);
        if (!in) subtitle[GitHub]->setText("Not connected"), nav[GitHub]->setNote({});
    }

    void connectGit() {
        if (!gitCode.isEmpty()) {
            QGuiApplication::clipboard()->setText(gitCode);
            QDesktopServices::openUrl(QUrl(gitPageUrl));
            return;
        }
        if (!git["browser"].toBool()) return git["gh"].toBool() ? signIn({"--gh"}, {}) : tokenDialog();
        signIn({"--browser"}, {});
    }

    void signIn(const QStringList &how, const QByteArray &input, Ran done = {}) {
        gitLink->button->setEnabled(false);
        gitStop = streamer(QStringList{"github", "login", "--format", "json"} + how, input, [this](const QString &line) {
            const auto said = QJsonDocument::fromJson(line.toUtf8());
            if (said["code"].toString().isEmpty()) return;
            gitCode = said["code"].toString();
            gitPageUrl = said["page"].toString();
            gitLink->button->setEnabled(true);
            dressGit();
        }, [=, this](bool ok, const QByteArray &out) {
            gitStop = {};
            gitCode.clear();
            gitLink->button->setEnabled(true);
            if (done) done(ok, out);
            else if (!ok) warn(lastWords(out));
            dressGit();
            if (ok) askGit([this] { good("Connected to GitHub as " + git["user"].toString()); });
        });
    }

    void tokenDialog() {
        auto *d = new QDialog(this);
        d->setObjectName("token");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle("Connect GitHub");
        auto *all = new QVBoxLayout(d);
        all->setContentsMargins(24, 20, 24, 20);
        all->setSpacing(10);
        auto *about = words("An access token lets Cr8 read your repositories, without your password. Make one on GitHub: everything is filled in there, so scroll down, press \"Generate token\" and copy it.");
        about->setMinimumWidth(440);
        all->addWidget(about);
        auto *make = new Button(Button::Plain, "github", "Make a token on GitHub");
        connect(make, &QPushButton::clicked, this, [this] { QDesktopServices::openUrl(QUrl(git["newToken"].toString())); });
        all->addWidget(make, 0, Qt::AlignLeft);
        auto *field = new QLineEdit;
        field->setEchoMode(QLineEdit::Password);
        field->setPlaceholderText("Paste it here");
        all->addWidget(field);
        auto *status = words({});
        status->hide();
        all->addWidget(status);
        auto *low = new QHBoxLayout;
        low->addStretch();
        auto *no = new Button(Button::Plain, {}, "Cancel"), *yes = new Button(Button::Primary, {}, "Connect");
        yes->setDefault(true);
        yes->setEnabled(false);
        connect(no, &QPushButton::clicked, d, &QDialog::reject);
        connect(field, &QLineEdit::textChanged, yes, [=](const QString &t) { yes->setEnabled(!t.trimmed().isEmpty()); });
        connect(yes, &QPushButton::clicked, this, [=, this, d = QPointer(d)] {
            yes->setEnabled(false);
            signIn({"--token-stdin"}, field->text().trimmed().toUtf8(), [=](bool ok, const QByteArray &out) {
                if (!d) return;
                if (ok) return d->accept();
                yes->setEnabled(true);
                status->setText(lastWords(out));
                status->setStyleSheet("color: " + Colors::now().red.name());
                status->show();
            });
        });
        low->addWidget(no);
        low->addWidget(yes);
        all->addLayout(low);
        d->open();
    }

    // Asks where repositories go, once. Then goes on with what needed it.
    void chooseFolder(const std::function<void()> &then) {
        const QString dir = pickFolder();
        if (dir.isEmpty()) return;
        runner({"github", "folder", dir}, [=, this](bool ok, const QByteArray &out) { ok ? askGit(then) : warn(lastWords(out)); });
    }

    void getRepo(const QString &name, bool start) {
        if (repoBusy.contains(name)) return;
        const QString folder = git["places"][name].toString();
        if (folder.isEmpty() && git["folder"].toString().isEmpty()) return chooseFolder([=, this] { if (!git["folder"].toString().isEmpty()) getRepo(name, start); });
        repoBusy[name] = folder.isEmpty() ? "Cloning" : "Looking for changes";
        repoSaid.remove(name);
        dressRepo(name);
        streamer({"github", start ? "run" : "clone", name}, {}, [=, this](const QString &line) {
            repoBusy[name] = line;
            dressRepo(name);
        }, [=, this](bool ok, const QByteArray &out) {
            repoBusy.remove(name);
            repoSaid[name] = {ok, out};
            if (ok) good(QString::fromUtf8(out).trimmed().section('\n', -1));
            else warn(lastWords(out));
            askGit();
            refresh();
        });
    }

    void openRepo(const QString &name) {
        if (const QString dir = git["places"][name].toString(); !dir.isEmpty()) QDesktopServices::openUrl(QUrl::fromLocalFile(dir));
    }

    void showSaid(const QString &name) {
        if (repoSaid.contains(name)) showText(name, LogReader(true).read(repoSaid[name].second), true);
    }

    // Without a Dockerfile, Cr8 writes one. Here it can be read, and put into the project.
    void showWritten(const QString &name) {
        const QString dir = git["places"][name].toString();
        if (dir.isEmpty()) return;
        runner({"init", "--print", dir}, [=, this](bool ok, const QByteArray &out) {
            if (!ok) return warn(lastWords(out));
            auto *keep = new Button(Button::Primary, "save", "Put this into the project");
            auto *d = showText(name, QString::fromUtf8(out), false);
            d->layout()->addWidget(keep);
            d->layout()->setAlignment(keep, Qt::AlignRight);
            connect(keep, &QPushButton::clicked, d, [=, this] {
                d->close();
                runner({"init", "--yes", dir}, [this](bool ok, const QByteArray &out) { ok ? good(lastWords(out)) : warn(lastWords(out)); });
            });
        });
    }

    QDialog *showText(const QString &name, const QString &text, bool end) {
        auto *d = new QDialog(this);
        d->setObjectName("text");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle(name);
        d->resize(760, 480);
        auto *l = new QVBoxLayout(d);
        auto *all = new QPlainTextEdit(text);
        all->setReadOnly(true);
        all->setFont(QFontDatabase::systemFont(QFontDatabase::FixedFont));
        l->addWidget(all);
        d->open();
        if (end) all->verticalScrollBar()->setValue(all->verticalScrollBar()->maximum());
        return d;
    }

    // The containers that were made from a repository's folder on this computer.
    QList<QJsonObject> repoContainers(const QString &name, bool running) const {
        QList<QJsonObject> out;
        const QString dir = git["places"][name].toString();
        for (const auto &c : known) if (!dir.isEmpty() && c["Labels"]["com.docker.compose.project.working_dir"] == dir && isUp(c) == running) out << c;
        return out;
    }

    void dressRepo(const QString &name) {
        for (int i = 0; i < repos->topLevelItemCount(); i++) {
            if (auto *row = static_cast<Row *>(repos->topLevelItem(i)); row->id() == name) dressRepo(row);
        }
    }
    void dressRepo(Row *row) {
        const QString name = row->id(), kind = row->data(2, Qt::UserRole).toString(), with = row->data(2, Qt::UserRole + 50).toString();
        const bool here = !git["places"][name].toString().isEmpty(), works = repoBusy.contains(name), failed = repoSaid.contains(name) && !repoSaid[name].first;
        const auto up = repoContainers(name, true);
        const Tone tone = works ? Tone::Wait : failed ? Tone::Bad : !up.isEmpty() ? Tone::Good : here ? Tone::Accent : Tone::Plain;
        row->setText(1, works ? "Working" : failed ? "Failed" : !up.isEmpty() ? "Running" : here ? "On this computer" : "On GitHub");
        row->setData(1, List::Pill, int(tone));
        row->setData(1, List::Sub, works ? repoBusy[name] : failed ? lastWords(repoSaid[name].second).simplified() : kind == "compose" ? "Has a compose file" : kind == "dockerfile" ? "Has a Dockerfile" : kind == "guess" ? "Cr8 sees " + with : with.isEmpty() ? "Nothing Cr8 can build" : "Is " + with);
        row->setData(0, List::Pill, int(tone));
        QStringList links, buttons;
        if (!works && !failed) for (int p : webPorts(up)) links << QString::number(p);
        if (!works && links.isEmpty() && !kind.isEmpty()) links << (failed ? "Try again" : up.isEmpty() ? "Build and run" : "Build again");
        if (here && kind == "guess") buttons << "file|Show how Cr8 builds it";
        if (repoSaid.contains(name)) buttons << "terminal|Show what the build said";
        if (!up.isEmpty()) buttons << "stop|Stop";
        else if (here) buttons << "folder|Open the folder";
        else buttons << "save|Only clone";
        row->setData(2, List::Links, links);
        row->setData(4, List::Buttons, works ? QStringList() : buttons);
    }

    void showRepos() {
        if (git["user"].toString().isEmpty()) return;
        int can = 0;
        fill(repos, repoList, [&](const QJsonObject &r) {
            const QString name = r["Name"].toString(), about = r["About"].toString();
            const double pushed = r["Pushed"].toDouble();
            can += !r["Kind"].toString().isEmpty();
            auto *row = new Row({name});
            List::height(row, 60);
            row->setData(0, Qt::UserRole, name);
            row->setData(0, List::Glyph, "github");
            row->setData(0, List::Sub, QStringList{r["Private"].toBool() ? "Private" : "Public", r["Language"].toString(), about.simplified()}.filter(QRegularExpression(".")).join(", "));
            row->setData(2, Qt::UserRole, r["Kind"].toString());
            row->setData(2, Qt::UserRole + 50, r["With"].toString());
            row->number(3, pushed ? ago(QDateTime::currentSecsSinceEpoch() - qint64(pushed)) : "Never", pushed);
            dressRepo(row);
            return row;
        });
        nav[GitHub]->setNote(repoList.isEmpty() ? QString() : QString::number(repoList.size()));
        subtitle[GitHub]->setText(git["user"].toString() + (reposAsked && repoList.isEmpty() ? QString() : ", " + (repoList.size() == 1 ? "1 repository" : QString("%1 repositories").arg(repoList.size())) + QString(", Cr8 can run %1").arg(can)));
        applyFilter();
    }

    // ---- run an image ----

    // Docker cannot change a container's ports, folders or variables, so this is only there with our own engine.
    void edit(const QString &id) {
        const Failed no = [this](const QString &e, int) { warn(e); };
        get("/containers/" + id + "/json", [=, this](const QJsonDocument &c) {
            const auto open = [=, this](const QJsonArray &env) { runDialog({}, c.object(), env); };
            get("/images/" + enc(c["Image"].toString()) + "/json", [=](const QJsonDocument &i) { open(i["Config"]["Env"].toArray()); }, [=](auto &, int) { open({}); });
        }, no);
    }

    // Runs an image, or changes a container that is there.
#ifndef Q_OS_LINUX
    // Where things are kept, and how much containers may use together.
    void settingsDialog() {
        if (findChild<QDialog *>("preferences")) return;
        get("/_cr8/settings", [this](const QJsonDocument &now) {
            if (findChild<QDialog *>("preferences")) return;
            auto *d = new QDialog(this);
            d->setObjectName("preferences");
            d->setAttribute(Qt::WA_DeleteOnClose);
            d->setWindowTitle("Settings");
            auto *all = new QVBoxLayout(d);
            all->setContentsMargins(24, 16, 24, 20);
            all->setSpacing(6);
            const auto title = [=](const QString &t, const QString &about) {
                all->addSpacing(8);
                all->addWidget(label(t, 1, QFont::DemiBold));
                auto *a = words(about, true);
                a->setMinimumWidth(500);
                all->addWidget(a);
            };
#ifdef Q_OS_MACOS
            const QString here = "This Mac";
#else
            const QString here = "This PC";
#endif
            const auto folder = [=](const QString &name, const QString &value) {
                auto *line = new QHBoxLayout;
                auto *f = new QLineEdit(value);
                f->setObjectName(name);
                auto *pick = new Button(Button::Plain, "folder", "Choose…");
                connect(pick, &QPushButton::clicked, d, [=] {
                    if (const auto dir = QFileDialog::getExistingDirectory(d, "Choose a folder"); !dir.isEmpty()) f->setText(dir);
                });
                line->addWidget(f, 1);
                line->addWidget(pick);
                all->addLayout(line);
                return f;
            };
            title("Storage", QString("Images, containers and volumes. They use %1, and %2 is free on that disk. When you choose another folder, everything moves there.").arg(sizeText(now["used"].toDouble()), sizeText(now["free"].toDouble())));
            auto *storage = folder("storage", now["storage"].toString());
            title("Temporary files", "For downloads and builds. Empty keeps them with the storage.");
            auto *temp = folder("temp", now["temp"].toString());
#ifdef Q_OS_MACOS
            title("Folders", "The folders of this Mac that containers may use, with commas between them. The Linux machine only sees those that one does use.");
            QStringList shared;
            for (const QJsonValue f : now["folders"].toArray()) shared << f.toString();
            auto *folders = new QLineEdit(shared.join(", "));
            folders->setObjectName("folders");
            all->addWidget(folders);
#endif
            const double gb = 1 << 30;
            const auto number = [=](const QString &name, int least, int most, int value, const QString &unit) {
                auto *n = new QSpinBox;
                n->setObjectName(name);
                n->setRange(least, qMax(least, most));
                n->setValue(value);
                n->setSuffix(unit);
                n->setFixedWidth(150);
                all->addWidget(n);
                return n;
            };
            QSpinBox *memory = nullptr, *cpus = nullptr; // Windows containers use the PC's directly, so there is nothing to set
            if (now["memory"].isDouble()) {
                title("Memory", QString("The most that all containers use together. %1 has %2 GB, and needs some for itself.").arg(here).arg(qRound(now["macMemory"].toDouble() / gb)));
                memory = number("memory", 1, int(now["macMemory"].toDouble() / gb), qRound(now["memory"].toDouble() / gb), " GB");
                title("Processors", QString("%1 has %2.").arg(here).arg(now["macCpus"].toInt()));
                cpus = number("cpus", 1, now["macCpus"].toInt(), now["cpus"].toInt(), {});
            }
            const int memoryBefore = memory ? memory->value() : 0, cpusBefore = cpus ? cpus->value() : 0;
            const QStringList before{storage->text(), temp->text()};
#ifdef Q_OS_MACOS
            auto *tidy = new Tick("Delete what builds leave behind when nothing used it for a week");
            tidy->setToolTip("The build cache, and images that lost their name to a newer one. Never containers, volumes or images with a name.");
            tidy->setChecked(now["tidy"].toInt(7) > 0);
            all->addSpacing(8);
            all->addWidget(tidy);
            const bool tidied = tidy->isChecked();
            const QString foldersBefore = folders->text();
#endif
            auto *status = words({});
            status->setMinimumWidth(500);
            status->setMaximumWidth(700);
            all->addSpacing(6);
            all->addWidget(status);
            auto *cancel = new Button(Button::Plain, {}, "Cancel");
            auto *save = new Button(Button::Primary, "check", "Save");
            for (auto *b : d->findChildren<QPushButton *>()) b->setAutoDefault(false);
            cancel->setAutoDefault(false);
            save->setDefault(true);
            auto *foot = new QHBoxLayout;
            foot->addStretch();
            foot->addWidget(cancel);
            foot->addWidget(save);
            all->addLayout(foot);
            connect(cancel, &QPushButton::clicked, d, &QDialog::reject);
            connect(save, &QPushButton::clicked, d, [=, this] {
                QJsonObject change;
                if (storage->text().trimmed() != before[0]) change["storage"] = storage->text().trimmed();
                if (temp->text() != before[1]) change["temp"] = temp->text().trimmed();
#ifdef Q_OS_MACOS
                if (folders->text() != foldersBefore) change["folders"] = folders->text();
                if (tidy->isChecked() != tidied) change["tidy"] = tidy->isChecked() ? "7" : "off";
#endif
                if (memory && memory->value() != memoryBefore) change["memory"] = QString::number(memory->value()) + "g";
                if (cpus && cpus->value() != cpusBefore) change["cpus"] = QString::number(cpus->value());
                if (change.isEmpty()) return d->accept();
                if (!sure("Restart the engine?", QString("Running containers stop for this.%1").arg(change.contains("storage") ? " Everything moves to " + change["storage"].toString() + ". To another drive that can take a while." : ""), "Save and restart")) return;
                save->setEnabled(false);
                status->setText(change.contains("storage") ? "Moving everything. You can close this window; the move goes on." : "Restarting the engine");
                status->setStyleSheet("color: " + Colors::now().text.name());
                call("POST", "/_cr8/settings", QJsonDocument(change).toJson(QJsonDocument::Compact), [=, this, d = QPointer(d)](const QJsonDocument &saved) {
                    if (d) d->accept();
                    // Until someone closes it, because nothing else says where the copy is.
                    if (const QString left = saved["left"].toString(); !left.isEmpty()) toast->say("Everything is in the new folder. The old copy is still in " + left + ". Delete it when everything works.", Tone::Good, 0);
                    else good("The settings are saved");
                    refresh();
                }, [=, this, d = QPointer(d)](const QString &e, int) {
                    if (!d) return warn(e);
                    status->setText(e);
                    status->setStyleSheet("color: " + Colors::now().red.name());
                    save->setEnabled(true);
                });
            });
            d->open();
        });
    }
#endif

    void runDialog(const QString &preset = {}, const QJsonObject &container = {}, const QJsonArray &imageEnv = {}) {
        if (findChild<QDialog *>("run")) return;
        auto *d = new QDialog(this);
        d->setObjectName("run");
        d->setAttribute(Qt::WA_DeleteOnClose);
        const bool change = !container.isEmpty();
        const auto now = currentOf(container, imageEnv);
        const auto labels = container["Config"]["Labels"];
        const QString id = container["Id"].toString(), known = container["Name"].toString().mid(1);
        d->setWindowTitle(change ? "Change " + known : "Run an image");
        d->setMinimumWidth(540);
        const bool win = os == "windows";
        auto *frame = new QVBoxLayout(d);
        frame->setContentsMargins(24, 20, 12, 20);
        frame->setSpacing(6);
        frame->setSizeConstraint(QLayout::SetFixedSize); // grows and shrinks with the rows
        auto *form = new QWidget;
        auto *all = new QVBoxLayout(form);
        all->setContentsMargins(0, 0, 12, 0); // room for the scroll bar
        all->setSpacing(6);
        const auto setting = [&](const char *name) { return labels[QString("cr8.") + name].toString() == "true"; };
        const auto title = [](const QString &t, const QString &about, QBoxLayout *to, QWidget *buddy) {
            auto *l = label(t, 1, QFont::DemiBold);
            l->setBuddy(buddy);
            to->addSpacing(8);
            to->addWidget(l);
            if (!about.isEmpty()) {
                auto *a = words(about, true);
                a->setMinimumWidth(490);
                to->addWidget(a);
            }
            to->addWidget(buddy);
        };
        auto *image = new QLineEdit(preset), *name = new QLineEdit;
        image->setPlaceholderText(win ? "hello-world" : "nginx:latest");
        name->setPlaceholderText("Docker picks one if you do not");
        QStringList have;
        for (const QJsonValue i : std::as_const(imageList)) {
            if (const auto tag = i["RepoTags"][0].toString(); !tag.isEmpty() && tag != "<none>:<none>") have << tag;
        }
        auto *suggest = new QCompleter(have, image);
        suggest->setFilterMode(Qt::MatchContains);
        suggest->setCaseSensitivity(Qt::CaseInsensitive);
        image->setCompleter(suggest);
        auto *ports = new Pairs("Port here, like 8080", "Port in the container, like 80", "Add a port");
        auto *env = new Pairs("Name", "Value", "Add a variable");
        auto *binds = new Pairs(win ? R"(C:\site)" : "Folder or volume name", win ? R"(C:\app)" : "/app", "Add a folder or volume", true);
        auto *restart = new QWidget;
        auto *choices = new QHBoxLayout(restart);
        choices->setContentsMargins(0, 0, 0, 0);
        choices->setSpacing(4);
        auto *policy = new QButtonGroup(restart);
        for (const auto &[text, value] : {std::pair("Never", "no"), std::pair("Always, unless I stop it", "unless-stopped"), std::pair("When it crashes", "on-failure")}) {
            auto *b = new Button(Button::Segment, {}, text);
            b->setProperty("policy", value);
            const QString has = container["HostConfig"]["RestartPolicy"]["Name"].toString().replace("always", "unless-stopped");
            b->setChecked(policy->buttons().isEmpty() || has == value);
            policy->addButton(b);
            choices->addWidget(b);
        }
        choices->addStretch();
        auto *open = new Tick("Let other computers connect to these ports");
        open->setChecked(now.open);
        auto *sick = new Tick("Also when its health check keeps failing");
        sick->setChecked(setting("restart-unhealthy") || labels["autoheal"].toString() == "true");
        auto *mine = new Tick("Files it makes in my folders belong to me, not to root");
        mine->setToolTip("Leave this off for images that ask for a PUID: they already do this themselves.");
        mine->setChecked(setting("own-files"));

        if (change) {
            const QString project = labels["com.docker.compose.project"].toString();
            all->addWidget(words(QString(container["State"]["Running"].toBool() ? "It restarts to use the new settings. Files saved inside it stay." : "It uses the new settings the next time it starts.")
                + (project.isEmpty() ? "" : " It belongs to the project " + project.toHtmlEscaped() + ": when its compose file changes, what that file says counts again."), true));
            image->setParent(form), name->setParent(form);
            image->hide(), name->hide();
        } else {
            title("Image", {}, all, image);
            title("Name", {}, all, name);
        }
        // The tabs are as tall as the tallest, so that nothing jumps when changing between them.
        auto *tabs = new QWidget;
        auto *heads = new QHBoxLayout(tabs);
        heads->setContentsMargins(0, 0, 0, 0);
        heads->setSpacing(4);
        auto *pages = new QStackedWidget;
        enum Tab { General, Network, Environment, Volumes };
        const auto tab = [&](const QString &text) {
            auto *b = new Button(Button::Segment, {}, text);
            auto *page = new QWidget;
            auto *l = new QVBoxLayout(page);
            l->setContentsMargins(0, 0, 0, 0);
            l->setSpacing(6);
            const int n = pages->addWidget(page);
            connect(b, &QPushButton::toggled, pages, [=](bool on) { if (on) pages->setCurrentIndex(n); });
            heads->addWidget(b);
            return std::pair(b, l);
        };
        const auto [generalTab, general] = tab("General");
        const auto [networkTab, network] = tab("Network");
        const auto [environmentTab, environment] = tab("Environment");
        const auto [volumesTab, volume] = tab("Volumes");
        heads->addStretch();
        const QList<QPushButton *> tabButtons{generalTab, networkTab, environmentTab, volumesTab};
        const auto show = [=](Tab t) { tabButtons[t]->setChecked(true); };
        all->addSpacing(12);
        all->addWidget(tabs);
        all->addWidget(pages);

        auto *options = new QLineEdit, *command = new QLineEdit;
        options->setObjectName("options"), command->setObjectName("command");
        if (change) {
            options->setParent(form), command->setParent(form);
            options->hide(), command->hide();
        } else {
            options->setPlaceholderText("Optional, like -it --memory 512m");
            command->setPlaceholderText(win ? "Optional, like cmd /c dir" : "Optional, like sh -c \"echo hello && sleep 60\"");
            title("Command", "Runs when the container starts, instead of the image's own command.", general, command);
            title("Parameters", "The same options as for cr8 run. They are added to what the other fields say.", general, options);
            auto *help = new Button(Button::Ghost, "help", {}, "Show all parameters");
            help->setObjectName("help");
            connect(help, &QPushButton::clicked, d, [=, this] { optionsDialog(d); });
            auto *line = new QHBoxLayout;
            general->removeWidget(options);
            line->addWidget(options, 1);
            line->addWidget(help);
            general->addLayout(line);
        }
        title("Restart it", {}, general, restart);
        general->addWidget(sick);
        title("Ports", {}, network, ports);
        network->addWidget(open);
        title("Variables", {}, environment, env);
        title("Folders and volumes", "What the container saves there stays when it is deleted. End the right side with :ro if it may only read.", volume, binds);
        volume->addWidget(mine);
        for (auto *l : {general, network, environment, volume}) l->addStretch();
        mine->setVisible(ownEngine && !win);
        sick->setVisible(ownEngine);
        // How much is filled in, also while another tab is open.
        for (const auto &[rows, button] : {std::pair(ports, networkTab), std::pair(env, environmentTab), std::pair(binds, volumesTab)}) {
            rows->changed = [rows = rows, button = button, name = button->text()] {
                const auto n = rows->values().size();
                button->setText(n ? QString("%1 (%2)").arg(name).arg(n) : name);
            };
        }
        show(change ? Network : General);
        ports->setObjectName("ports");
        env->setObjectName("env");
        for (const auto &[rows, list] : {std::pair(ports, now.ports), std::pair(env, now.env), std::pair(binds, now.folders)}) {
            for (const auto &[a, b] : list) rows->add(a, b);
            if (list.isEmpty()) rows->add();
        }
        frame->addWidget(new Fitted(form));

        auto *progress = new QProgressBar;
        progress->setTextVisible(false);
        progress->setFixedHeight(6);
        progress->hide();
        auto *status = words({});
        status->setMinimumWidth(490);
        status->setMaximumWidth(700);
        status->hide();
        frame->addSpacing(8);
        frame->addWidget(progress);
        frame->addWidget(status);
        auto *cancel = new Button(Button::Plain, {}, "Cancel");
        auto *run = new Button(Button::Primary, change ? "check" : "play", change ? "Save" : "Run");
        run->setDefault(true);
        cancel->setAutoDefault(false);
        for (auto *b : d->findChildren<QPushButton *>()) if (b != run) b->setAutoDefault(false);
        auto *foot = new QHBoxLayout;
        foot->setContentsMargins(0, 0, 12, 0);
        foot->addStretch();
        foot->addWidget(cancel);
        foot->addWidget(run);
        frame->addSpacing(6);
        frame->addLayout(foot);
        connect(cancel, &QPushButton::clicked, d, &QDialog::reject);

        // An image that is here says which ports it listens on, so nobody has to look that up.
        const auto suggestPorts = [=, this] {
            const QString tag = image->text().trimmed();
            if (!have.contains(tag) || !ports->values().isEmpty()) return;
            get("/images/" + enc(tag) + "/json", [=, ports = QPointer(ports), field = QPointer(image)](const QJsonDocument &i) {
                if (!ports || field->text().trimmed() != tag || !ports->values().isEmpty()) return;
                const auto exposed = i["Config"]["ExposedPorts"].toObject().keys();
                if (exposed.isEmpty()) return;
                auto first = ports->findChildren<QLineEdit *>();
                for (qsizetype k = 0; k < exposed.size(); k++) {
                    const QString inside = exposed[k].endsWith("/tcp") ? exposed[k].chopped(4) : exposed[k];
                    const int n = inside.section('/', 0, 0).toInt();
                    const QString here = QString::number(n < 1024 ? 8000 + n : n);
                    if (k == 0 && first.size() > 1) first[0]->setText(here), first[1]->setText(inside);
                    else ports->add(here, inside);
                }
            }, [](auto &, int) {});
        };
        connect(image, &QLineEdit::editingFinished, d, suggestPorts);
        connect(suggest, qOverload<const QString &>(&QCompleter::activated), d, [=] { QTimer::singleShot(0, d, suggestPorts); });
        suggestPorts();

        const auto check = [=] { run->setEnabled(change || !image->text().trimmed().isEmpty()); };
        connect(image, &QLineEdit::textChanged, d, check);
        check();
        const Progress say = [=, d = QPointer(d)](const QString &text, double share, bool bad) {
            if (!d) return;
            status->setText(text);
            status->show();
            status->setStyleSheet("color: " + (bad ? Colors::now().red : Colors::now().text).name());
            progress->setVisible(!bad);
            progress->setRange(0, share < 0 ? 0 : 1000);
            progress->setValue(int(share * 1000));
            run->setEnabled(bad);
        };
        const auto wasPorts = ports->values(), wasEnv = env->values(), wasFolders = binds->values();
        const auto wasSick = sick->isChecked(), wasMine = mine->isChecked();
        const QString wasPolicy = policy->checkedButton()->property("policy").toString();
        connect(run, &QPushButton::clicked, d, [=, this, asker = QPointer(d)] {
            QJsonObject exposed, bindings;
            for (auto [here, inside] : ports->values()) {
                if (here.isEmpty()) here = inside.section('/', 0, 0);
                if (inside.isEmpty()) inside = here;
                auto p = parsePort(here + ':' + inside);
                if (!p) return show(Network), say("Ports are numbers, like 8080 here and 80 in the container. Check " + here + " and " + inside + ".", 0, true);
                if (open->isChecked() && !here.contains(':')) p->ip = now.everyone;
                exposed[p->inside] = QJsonObject();
                auto list = bindings[p->inside].toArray();
                list << QJsonObject{{"HostIp", p->ip}, {"HostPort", p->host}};
                bindings[p->inside] = list;
            }
            QJsonArray variables, folders;
            for (const auto &[key, value] : env->values()) {
                if (key.isEmpty()) return show(Environment), say("The value " + value + " needs a name.", 0, true);
                const auto kept = wasEnv.indexOf(std::pair(key, value)); // spaces around it are not in the field
                variables << key + '=' + (kept < 0 ? value : now.env[kept].second);
            }
            for (const auto &[here, inside] : binds->values()) {
                if (here.isEmpty() || inside.isEmpty()) return show(Volumes), say("A folder needs both sides: where it is here, and where the container sees it.", 0, true);
                folders << here + ':' + inside;
            }
            const QString from = image->text().trimmed(), called = name->text().trimmed();
            const QJsonObject again{{"Name", policy->checkedButton()->property("policy").toString()}};
            QJsonObject marks;
            if (sick->isChecked() != wasSick) marks["cr8.restart-unhealthy"] = sick->isChecked() ? "true" : "false";
            if (sick->isChecked() != wasSick && labels["autoheal"].isString()) marks["autoheal"] = marks["cr8.restart-unhealthy"];
            if (mine->isChecked() != wasMine) marks["cr8.own-files"] = mine->isChecked() ? "true" : "false";
            if (change) {
                // Only what was changed, so the rest stays exactly as it was.
                QJsonObject body;
                if (ports->values() != wasPorts || open->isChecked() != now.open) body["PortBindings"] = bindings;
                if (env->values() != wasEnv) body["Env"] = variables;
                if (binds->values() != wasFolders) body["Binds"] = folders;
                if (again["Name"] != wasPolicy) body["RestartPolicy"] = again;
                if (!marks.isEmpty()) body["Labels"] = marks;
                if (body.isEmpty()) return d->accept();
                // Any change restarts one that runs. It may have started or stopped since this dialog opened. With --rm the engine refuses, and says why.
                const bool up = this->known.contains(id) ? isUp(this->known[id]) : container["State"]["Running"].toBool();
                if (up && !container["HostConfig"]["AutoRemove"].toBool() && !sure("Restart " + known + "?", "It is running. To use the new settings it is stopped and started again, which interrupts what it is doing and closes its connections. What it only has in memory is lost. Files saved inside it stay.", "Save and restart", d)) return;
                if (!asker) return;
                say("Saving", -1, false);
                return call("POST", "/_cr8/containers/" + id + "/edit", QJsonDocument(body).toJson(), [=, this, d = QPointer(d)](auto &) {
                    if (d) d->accept();
                    good("Changed " + known);
                    if (shown == id) showDetails(true);
                }, [=, this, d = QPointer(d)](const QString &e, int) { d ? say(e, 0, true) : warn(e); });
            }
            const QJsonObject body{{"Image", from}, {"Env", variables}, {"ExposedPorts", exposed}, {"Labels", marks},
                {"HostConfig", QJsonObject{{"PortBindings", bindings}, {"Binds", folders}, {"RestartPolicy", again}}}};
            const QString typed = options->text().trimmed(), starts = command->text().trimmed();
            if (typed.isEmpty() && starts.isEmpty()) return create(d, say, from, called.isEmpty() ? QString() : "?name=" + enc(called), QJsonDocument(body).toJson(), true);
            // The command line knows all options, so it puts the request together.
            say("Reading the parameters", -1, false);
            const QJsonObject all{{"Options", typed}, {"Command", starts}, {"Name", called}, {"Os", os}, {"Body", body}};
            streamer({"create", "--print"}, QJsonDocument(all).toJson(), [](auto &) {}, [=, this, d = QPointer(d)](bool ok, const QByteArray &out) {
                if (!d) return;
                const auto r = QJsonDocument::fromJson(out);
                if (!ok || !r.isObject()) return show(General), say(lastWords(out), 0, true);
                const QString platform = r["Platform"].toString(), pulls = r["Pull"].toString();
                const auto make = [=, this](bool mayPull) { create(d, say, from, "?name=" + enc(r["Name"].toString()) + "&platform=" + enc(platform), QJsonDocument(r["Body"].toObject()).toJson(), mayPull, platform); };
                if (pulls == "always") pull(d, say, from, platform, [=] { make(false); });
                else make(pulls != "never");
            });
        });
        (change ? ports->findChild<QLineEdit *>() : image)->setFocus();
        d->open();
    }

    // Everything that can go into the field for parameters, with a search.
    void optionsDialog(QDialog *over) {
        if (over->findChild<QDialog *>("parameters")) return;
        auto *d = new QDialog(over);
        d->setObjectName("parameters");
        d->setAttribute(Qt::WA_DeleteOnClose);
        d->setWindowTitle("Parameters");
        d->resize(640, 560);
        auto *l = new QVBoxLayout(d);
        l->setContentsMargins(20, 16, 20, 16);
        l->setSpacing(12);
        l->addWidget(words("Write them one after the other, with quotes around a value that has spaces: -it --memory 512m -e \"NAME=two words\"", true));
        auto *find = new QLineEdit;
        find->setPlaceholderText("Search");
        find->setClearButtonEnabled(true);
        find->addAction(lineIcon("search"), QLineEdit::LeadingPosition);
        l->addWidget(find);
        auto *area = new QScrollArea;
        area->setFrameShape(QFrame::NoFrame);
        area->setWidgetResizable(true);
        area->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
        l->addWidget(area, 1);
        auto *close = new Button(Button::Plain, {}, "Close");
        close->setAutoDefault(false);
        connect(close, &QPushButton::clicked, d, &QDialog::accept);
        l->addWidget(close, 0, Qt::AlignRight);
        d->open();
        runner({"create", "--options"}, [=, this, d = QPointer(d)](bool ok, const QByteArray &out) {
            if (!d) return;
            const auto all = QJsonDocument::fromJson(out);
            if (!ok || !all.isArray()) return area->setWidget(words(lastWords(out)));
            auto *page = new QWidget;
            auto *rows = new QVBoxLayout(page);
            rows->setContentsMargins(0, 0, 12, 0); // room for the scroll bar
            rows->setSpacing(10);
            QHash<QString, QWidget *> groups;
            QList<std::pair<QWidget *, QString>> lines; // each with what the search looks at
            QStringList groupOf;
            for (const QJsonValue o : all.array()) {
                const QString group = o["Group"].toString(), option = o["Option"].toString();
                if (!groups.contains(group)) rows->addWidget(groups[group] = label(group, 1.15, QFont::DemiBold));
                QString about = o["About"].toString() + '.';
                if (ownEngine && !o["Engines"].toString().split(' ').contains(os)) about += " Cr8's own engine cannot do this here yet.";
                auto *line = new QWidget;
                auto *two = new QVBoxLayout(line);
                two->setContentsMargins(0, 0, 0, 0);
                two->setSpacing(1);
                auto *name = words(option);
                name->setTextFormat(Qt::PlainText);
                name->setFont(QFontDatabase::systemFont(QFontDatabase::FixedFont));
                two->addWidget(name);
                two->addWidget(words(about, true));
                rows->addWidget(line);
                lines << std::pair(line, group + ' ' + option + ' ' + about);
                groupOf << group;
            }
            auto *none = words("No parameter matches.", true);
            none->hide();
            rows->addWidget(none);
            rows->addStretch();
            page->setAutoFillBackground(false);
            area->setWidget(page);
            page->setAutoFillBackground(false);
            area->viewport()->setAutoFillBackground(false);
            const auto filter = [=] {
                QSet<QString> left;
                for (qsizetype i = 0; i < lines.size(); i++) {
                    const bool fits = lines[i].second.contains(find->text().trimmed(), Qt::CaseInsensitive);
                    lines[i].first->setVisible(fits);
                    if (fits) left << groupOf[i];
                }
                for (auto it = groups.begin(); it != groups.end(); ++it) it.value()->setVisible(left.contains(it.key()));
                none->setVisible(left.isEmpty());
            };
            connect(find, &QLineEdit::textChanged, page, filter);
            filter();
        });
    }

    // What to show, how much is done (below 0: unknown), and whether it went wrong.
    using Progress = std::function<void(const QString &, double, bool)>;

    // Creates and starts the container, downloading the image first if it is not here. Closing the dialog stops the chain.
    void create(QPointer<QDialog> d, Progress say, const QString &image, const QString &query, const QByteArray &body, bool mayPull, const QString &platform = {}) {
        say("Creating the container", -1, false);
        call("POST", "/containers/create" + query, body, [=, this](const QJsonDocument &made) {
            const QString id = made["Id"].toString();
            call("POST", "/containers/" + id + "/start", {}, [=, this](auto &) {
                if (d) d->accept();
                good("Started " + image);
                go(Containers);
                get("/containers/json?all=1", [=, this](const QJsonDocument &list) {
                    showContainers(list);
                    if (!rows.contains(id)) return;
                    containers->clearSelection();
                    rows[id]->setSelected(true);
                });
            }, [=, this](const QString &e, int) {
                // Otherwise a second try would fail because the name is taken.
                call("DELETE", "/containers/" + id, {}, [](auto &) {}, [](auto &, int) {});
                say(e, 0, true);
            });
        }, [=, this](const QString &e, int code) {
            if (code != 404 || !mayPull || !d) return say(e, 0, true);
            pull(d, say, image, platform, [=, this] { create(d, say, image, query, body, false); });
        });
    }

    void pull(QDialog *d, Progress say, const QString &image, const QString &platform, std::function<void()> done) {
        say("Looking up the image", -1, false);
        const bool tagged = image.contains('@') || image.section('/', -1).contains(':');
        auto *r = send("POST", "/images/create?fromImage=" + enc(image) + (tagged ? "" : "&tag=latest") + (platform.isEmpty() ? "" : "&platform=" + enc(platform)));
        connect(d, &QDialog::finished, r, &QNetworkReply::abort);
        struct State {
            QByteArray rest;
            QString error;
            QHash<QString, QPair<double, double>> layers;
        };
        auto s = std::make_shared<State>();
        const auto read = [=] {
            s->rest += r->readAll();
            if (r->error() != QNetworkReply::NoError) return;
            for (qsizetype end; (end = s->rest.indexOf('\n')) >= 0; s->rest.remove(0, end + 1)) {
                const auto m = QJsonDocument::fromJson(s->rest.left(end));
                if (m["error"].isString()) s->error = m["error"].toString();
                auto &layer = s->layers[m["id"].toString()];
                if (m["status"] == "Downloading") layer = {m["progressDetail"]["current"].toDouble(), m["progressDetail"]["total"].toDouble()};
                else if (m["status"] == "Download complete") layer.first = layer.second;
            }
            double have = 0, total = 0;
            for (const auto &l : std::as_const(s->layers)) have += l.first, total += l.second;
            if (total > 0) say(have < total ? "Downloading " + sizeText(have) + " of " + sizeText(total) : "Unpacking", have < total ? have / total : -1, false);
        };
        connect(r, &QNetworkReply::readyRead, d, read);
        connect(r, &QNetworkReply::finished, d, [=] {
            read();
            if (r->error() != QNetworkReply::NoError) say(errorOf(r, s->rest), 0, true);
            else if (!s->error.isEmpty()) say(s->error, 0, true);
            else done();
        });
    }
};
