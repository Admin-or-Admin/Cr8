// Checks the window against a service with sample data, so it runs on every system without an engine. Each test has a window of its own.
//   window-test                  all of them
//   window-test networks         one of them
// CR8_PICTURES=FOLDER also saves pictures of the pages; CR8_DARK=1 makes them dark, CR8_FONT=20 the letters large.
#include "fake_service.h"

class WindowTest : public QObject {
    Q_OBJECT

    QTemporaryDir scratch;
    std::unique_ptr<FakeService> service;
    std::unique_ptr<Window> made;
    QStringList ran; // commands instead of the real program
    QByteArray typed; // what the last long command got as input
    Window::Line hear; // what it says, and how it ends
    Window::Ran end;
    QJsonObject reload, github;
    QString inside, tried; // what listens in a container, and how a connection to it goes

    void picture(QWidget *of, const char *name) {
        const auto folder = qEnvironmentVariable("CR8_PICTURES");
        if (folder.isEmpty()) return;
        QDir().mkpath(folder);
        QTest::qWait(400); // for it to be drawn
        of->grab().save(QDir(folder).filePath(QString(name) + ".png"));
    }

    QDialog *dialog(const char *name) { return made->findChild<QDialog *>(name); }

    static List *listIn(QDialog *d) { return static_cast<List *>(d->findChild<QTreeWidget *>()); }

    static void hit(List *list, const char *row, const char *what) { list->hit(static_cast<Row *>(find(list, row)), what); }

    void pick(const char *container) {
        made->containers->clearSelection();
        find(made->containers, container)->setSelected(true);
    }

    bool action(const QString &text) {
        for (auto *a : made->findChildren<QAction *>()) if (a->text() == text && a->isEnabled()) return a->trigger(), true;
        return false;
    }

private slots:
    void initTestCase() {
        QApplication::setOrganizationName("Cr8-test");
        QSettings::setPath(QSettings::NativeFormat, QSettings::UserScope, scratch.path());
        if (const int size = qEnvironmentVariableIntValue("CR8_FONT")) { // for people who need large letters
            QFont large = qApp->font();
            large.setPointSize(size);
            qApp->setFont(large);
        }
        if (qEnvironmentVariableIsSet("CR8_DARK")) {
            QPalette dark(QColor(0x2b2d30));
            dark.setColor(QPalette::Base, QColor(0x1e1f22));
            dark.setColor(QPalette::Accent, QColor(0x308cc6));
            qApp->setPalette(dark);
        }
    }

    void init() {
        ran.clear(), typed.clear(), inside.clear(), tried.clear();
        reload = {};
        github = {{"user", QJsonValue()}, {"folder", QJsonValue()}, {"places", QJsonObject()}, {"browser", true}, {"gh", true}, {"newToken", "https://github.com/settings/tokens/new"}};
        service = std::make_unique<FakeService>();
        qputenv("CR8_SOCKET", service->fullServerName().toUtf8());
        made = std::make_unique<Window>();
        auto &w = *made;
        w.streamer = [this](const QStringList &args, const QByteArray &input, Window::Line line, Window::Ran done) {
            ran << args.join(' ');
            typed = input;
            hear = line;
            end = done;
            return [] {};
        };
        w.routes = [](std::function<void(const QString &)> done) { done("default            192.168.1.254      UGScg                 en0\n10.210.1/24        utun4              USc                 utun4\n"); };
        w.pickFolder = [] { return QString("/home/me/code"); };
        w.runner = [this](const QStringList &args, Window::Ran done) {
            const QString all = args.join(' ');
            if (args[0] == "github") {
                ran << all;
                if (all.contains("folder")) github["folder"] = args[2];
                if (all.contains("logout")) github["user"] = QJsonValue();
                const auto repo = [](const char *name, const char *about, const char *language, const char *kind, int days, bool closed, const char *with = "") { return QJsonObject{{"Name", name}, {"With", with}, {"About", about}, {"Language", language}, {"Kind", kind}, {"Pushed", QDateTime::currentSecsSinceEpoch() - days * 86400}, {"Private", closed}}; };
                const QJsonArray list{repo("me/shop", "The shop, with its database", "TypeScript", "compose", 1, true), repo("me/site", "My home page", "Go", "dockerfile", 9, false), repo("team/notes", "", "", "", 40, true), repo("team/api", "Orders and payments", "Rust", "compose", 80, true), repo("me/blog", "", "JavaScript", "guess", 90, false, "Node.js in server"), repo("me/notepad", "", "JavaScript", "", 95, false, "a desktop program (Electron)")};
                return QTimer::singleShot(all.contains("repos") ? 400 : 20, made.get(), [=, this] { done(true, all.contains("repos") ? QJsonDocument(list).toJson() : QJsonDocument(github).toJson()); });
            }
            if (args[0] == "doctor") return QTimer::singleShot(20, made.get(), [=] { done(true, "Port 5432 is used by postgres.\n"); });
            if (all == "upgrade --json") return QTimer::singleShot(20, made.get(), [=] { done(true, R"([{"Name":"shop-web","Image":"shop/frontend:2.4","State":"newer","Before":null},{"Name":"shop-db","Image":"postgres:17-alpine","State":"newest","Before":{"At":1798452000,"Volumes":["shop_pgdata"]}},{"Name":"grafana","Image":"grafana/grafana:12.1.0","State":"unknown","Problem":"docker.io says you have reached its download limit","Before":null}])"); });
            if (args[0] == "exec") return ran << all, QTimer::singleShot(20, made.get(), [=, this] { done(true, (all.contains("/proc/net/tcp") ? inside : tried).toUtf8()); });
            if (!all.contains("--status")) ran << all;
            if (all == "create --options") return QTimer::singleShot(20, made.get(), [=] { done(true, R"([{"Group":"General","Option":"-i, --interactive","About":"Keeps the input open","Engines":"linux windows"},{"Group":"General","Option":"-t, --tty","About":"Gives the program a terminal","Engines":"linux windows"},{"Group":"Memory and processors","Option":"-m, --memory 512m","About":"The most memory it may use","Engines":"linux windows"},{"Group":"Memory and processors","Option":"--gpus all","About":"Gives it graphics cards","Engines":""}])"); });
            if (args[0] == "init") return QTimer::singleShot(20, made.get(), [=] { done(true, all.contains("--print") ? "Found Node.js in server.\n\n---- server/Dockerfile ----\nFROM node:22\n" : "Wrote server/Dockerfile, compose.yaml\n"); });
            if (all.contains(" -d ")) reload = {{"Project", "shop"}, {"On", true}, {"Every", args[args.indexOf("--every") + 1].chopped(1).toDouble()}, {"Last", "web is new in 380 ms"}, {"At", 1798452000}, {"Error", ""}, {"Page", QJsonArray{"3000"}}, {"Pages", QJsonArray{"http://localhost:13000"}}, {"Services", QJsonArray{"web"}}};
            if (all.contains("--stop")) reload["On"] = false;
            QTimer::singleShot(50, made.get(), [=, this] { done(true, QJsonDocument(reload.isEmpty() ? QJsonArray() : QJsonArray{reload}).toJson()); });
        };
        w.show();
        QTRY_VERIFY(find(w.containers, "web"));
    }

    void cleanup() {
        made.reset();
        service.reset();
    }

    void withoutService() {
        qputenv("CR8_SOCKET", "nothing-here");
        Window lost;
        lost.show();
        QTRY_VERIFY(says(&lost, "not answering") && says(&lost, "service does not answer"));
    }

    void containers() {
        auto &w = *made;
        const auto buttons = w.findChild<QWidget *>("side")->findChildren<QPushButton *>();
        // A hidden button has no place in the layout: it keeps the geometry it was made with.
        for (auto *a : buttons) for (auto *b : buttons) QVERIFY2(a == b || a->isHidden() || b->isHidden() || !a->geometry().intersects(b->geometry()), qPrintable(a->text() + " and " + b->text() + " overlap"));
        pick("web");
        QTRY_VERIFY(w.log->toPlainText().contains("listening on 3000"));
        QTRY_VERIFY(find(w.containers, "web")->text(5).endsWith("B"));
        picture(&w, "containers");
        clickInRow(w.containers, find(w.containers, "grafana"), 0);
        QCOMPARE(find(w.containers, "grafana")->text(1), "Stopping");
        QTRY_COMPARE(find(w.containers, "grafana")->text(1), "Stopped");
    }

    void logsOfAProject() {
        auto &w = *made;
        pick("shop");
        QTRY_COMPARE(w.log->toPlainText().count("listening on 3000"), 4);
        const QStringList lines = w.log->toPlainText().split('\n', Qt::SkipEmptyParts);
        QCOMPARE(lines.size(), 16);
        for (int i = 0; i < 16; i++) QVERIFY(lines[i].contains(QStringList{"starting", "WARN", "listening", "ERROR"}[i / 4]));
        QVERIFY(w.log->toPlainText().contains("api     starting"));
        picture(&w, "project-log");
        confirm("Clear log");
        for (auto *b : w.findChildren<QPushButton *>()) if (b->toolTip() == "Clear log…") b->click();
        QTRY_COMPARE(service->cleared.size(), 4);
        QVERIFY(w.log->toPlainText().isEmpty());
    }

    void updates() {
        auto &w = *made;
        const auto open = [&] {
            QTRY_VERIFY(!dialog("updates"));
            button(&w, "Updates")->click();
            QTRY_VERIFY(dialog("updates") && listIn(dialog("updates"))->topLevelItemCount() == 3);
        };
        open();
        QCOMPARE(find(listIn(dialog("updates")), "shop-web")->text(1), "Newer image");
        picture(dialog("updates"), "updates");
        ran.clear();
        hit(listIn(dialog("updates")), "shop-web", "link Update");
        QTRY_VERIFY(ran.contains("upgrade shop-web"));
        open();
        confirm("Go back");
        hit(listIn(dialog("updates")), "shop-db", "link Go back");
        QTRY_VERIFY(ran.contains("upgrade --undo -y shop-db"));
    }

    void startupAndSettings() {
        auto &w = *made;
        pick("web");
        w.look(Window::Startup);
        QTRY_VERIFY(says(w.startup, "started"));
        picture(&w, "startup");
        w.look(Window::Settings);
        QTRY_VERIFY(says(w.settings, "node server.js"));
        picture(&w, "settings");
    }

    void changingAContainer() {
        auto &w = *made;
        QStringList asked; // what the warnings said
        const auto open = [&](const char *name) {
            pick(name);
            w.look(Window::Settings);
            QTRY_VERIFY(action("Change…"));
            QTRY_VERIFY(dialog("run"));
        };
        const auto port = [&] { return dialog("run")->findChild<QWidget *>("ports")->findChildren<QLineEdit *>()[0]; };
        const auto save = [&](const QString &text) {
            QTimer::singleShot(100, &w, [&, text] {
                auto *box = qobject_cast<QMessageBox *>(QApplication::activeModalWidget());
                if (!box) return;
                asked << box->text();
                if (auto *b = button(box, text)) b->click(); else box->reject();
            });
            button(dialog("run"), "Save")->click();
            QTest::qWait(200); // also when nothing asks
        };
        open("web");
        QCOMPARE(port()->text(), "3000");
        picture(dialog("run"), "change");
        port()->setText("3005");
        save("Cancel");
        QCOMPARE(asked, QStringList{"Restart shop-web?"});
        QVERIFY(service->edited.isNull() && dialog("run")->isVisible() && port()->text() == "3005");
        save("Save and restart");
        QTRY_VERIFY(!service->edited.isNull());
        QCOMPARE(service->edited, QJsonDocument::fromJson(R"({"PortBindings":{"3000/tcp":[{"HostIp":"","HostPort":"3005"}],"9229/tcp":[{"HostIp":"127.0.0.1","HostPort":"9229"}]}})"));
        QTRY_VERIFY(!dialog("run"));
        // One that is stopped is changed without asking.
        service->edited = {};
        open("worker");
        port()->setText("3006");
        save("Cancel");
        QTRY_VERIFY(!service->edited.isNull());
        QCOMPARE(asked.size(), 2);
    }

    void settings_data() {
        QTest::addColumn<bool>("windows");
        QTest::addColumn<QString>("field");
        QTest::addColumn<QString>("folder");
        QTest::newRow("a Linux machine") << false << "storage" << "/Volumes/Other";
#ifdef Q_OS_WIN
        QTest::newRow("Windows containers") << true << "temp" << "D:/temp";
#endif
    }

    void settings() {
#ifdef Q_OS_LINUX
        QSKIP("there is nothing to set on Linux");
#endif
        QFETCH(bool, windows);
        QFETCH(QString, field);
        QFETCH(QString, folder);
        service->windows = windows;
        made->prefs->click();
        QTRY_VERIFY(dialog("preferences"));
        auto *d = dialog("preferences");
        picture(d, windows ? "preferences-windows" : "preferences");
        QJsonObject want{{field, folder}};
        d->findChild<QLineEdit *>(field)->setText(folder);
        auto *memory = d->findChild<QSpinBox *>("memory");
        QCOMPARE(!memory, windows); // Windows containers have no machine to limit
        if (memory) memory->setValue(6), want["memory"] = "6g";
        confirm("Save and restart");
        button(d, "Save")->click();
        QTRY_VERIFY(!service->changed.isNull() && !dialog("preferences"));
        QCOMPARE(service->changed, QJsonDocument(want));
    }

    void hotReload() {
        auto &w = *made;
        clickInRow(w.containers, find(w.containers, "shop"), 1);
        auto *card = w.findChild<QFrame *>("card");
        QVERIFY(card && button(card, "Turn on"));
        QCOMPARE(card->findChild<QComboBox *>()->currentText(), "Port 3000"); // the page and not the database
        card->findChild<QDoubleSpinBox *>()->setValue(2.5);
        for (auto *a : card->findChild<QMenu *>()->actions()) if (a->data() != "web") a->trigger();
        button(card, "Turn on")->click();
        QTRY_VERIFY(button(card, "Turn off"));
        QVERIFY(ran.contains("compose -p shop --project-directory /home/me/code/shop watch -d --every 2.5s --no-up --page 3000 web"));
        QVERIFY(says(card, "web is new in 380 ms"));
        picture(&w, "reload");
        reload["Error"] = "service web: RUN: The command 'npm run build' returned a non-zero code: 1";
        w.go(Window::Containers);
        w.go(Window::Reload);
        QTRY_VERIFY(says(card, "npm run build") && says(card, "Problem"));
        QTRY_VERIFY(button(card, "Turn off")->isEnabled());
        button(card, "Turn off")->click();
        QTRY_VERIFY(button(card, "Turn on"));
    }

    void runningAnImage() {
        auto &w = *made;
        for (auto *s : w.findChildren<QShortcut *>()) if (s->key() == QKeySequence::New) emit s->activated();
        QTRY_VERIFY(dialog("run"));
        auto *d = dialog("run");
        const auto field = [&](const char *name) { return d->findChild<QWidget *>(name); };
        auto *image = d->findChildren<QLineEdit *>()[0];
        image->setText("redis:8");
        emit image->editingFinished();
        QTRY_COMPARE(field("ports")->findChildren<QLineEdit *>()[0]->text(), "8080"); // what the image says
        QVERIFY(field("command")->isVisible() && !field("ports")->isVisible());
        picture(d, "run");
        // A mistake opens the tab it is in.
        field("ports")->findChildren<QLineEdit *>()[0]->setText("nonsense");
        button(d, "Run")->click();
        QVERIFY(field("ports")->isVisible() && says(d, "Ports are numbers"));
        for (auto *b : field("ports")->findChildren<QPushButton *>()) if (b->accessibleName() == "Remove") b->click();
        // The parameters may be secret, so they are not on a command line.
        d->findChild<QLineEdit *>("options")->setText("-it -e SECRET=x");
        d->findChild<QLineEdit *>("command")->setText("sh -c 'echo hi'");
        button(d, "Run")->click();
        const auto asked = QJsonDocument::fromJson(typed);
        QCOMPARE(ran.last(), "create --print");
        QVERIFY(asked["Options"] == "-it -e SECRET=x" && asked["Command"] == "sh -c 'echo hi'" && asked["Body"]["Image"] == "redis:8");
        end(false, "cr8: unknown option --nope. Press ? to see all of them.\n");
        QVERIFY(says(d, "unknown option --nope"));
        button(d, "Run")->click();
        end(true, R"({"Body":{"Image":"redis:8","Tty":true,"Cmd":["sh"]},"Name":"n","Platform":"","Pull":"missing"})");
        QTRY_VERIFY(QJsonDocument::fromJson(service->sent)["Cmd"][0] == "sh");
    }

    void community() {
        auto &w = *made;
        QUrl opened;
        w.openLink = [&](const QUrl &link) { opened = link; };
        w.go(Window::Community);
        auto *form = w.findChild<QStackedWidget *>("letters")->currentWidget();
        auto *send = w.findChild<QPushButton *>("send");
        send->click();
        QVERIFY(opened.isEmpty()); // an empty form is not sent
        form->findChildren<QLineEdit *>()[0]->setText("It & breaks");
        for (auto *f : form->findChildren<QPlainTextEdit *>()) f->setPlainText("one\ntwo +#");
        picture(&w, "community");
        send->click();
        const QUrlQuery q(opened);
        QCOMPARE(q.queryItemValue("title", QUrl::FullyDecoded), "It & breaks");
        QCOMPARE(q.queryItemValue("steps", QUrl::FullyDecoded), "one\ntwo +#");
    }

    void imagesAndCleaning() {
        auto &w = *made;
        w.go(Window::Images);
        QTRY_VERIFY(w.images->topLevelItemCount());
        picture(&w, "images");
        w.go(Window::Clean);
        QTRY_VERIFY(w.junk->topLevelItemCount());
        const auto ticked = [&] {
            QStringList out;
            for (int i = 0; i < w.junk->topLevelItemCount(); i++) if (auto *row = w.junk->topLevelItem(i); row->checkState(0) == Qt::Checked) out << row->text(1);
            return out;
        };
        // Volumes and containers are never chosen by themselves.
        QVERIFY(!ticked().contains("Volume") && !ticked().contains("Container"));
        picture(&w, "clean");
        button(&w, "Select all")->click();
        QCOMPARE(ticked().size(), w.junk->topLevelItemCount());
        button(&w, "Select none")->click();
        QVERIFY(ticked().isEmpty());
    }

    void snapshots() {
        auto &w = *made;
        w.go(Window::Volumes);
        QTRY_VERIFY(find(w.volumes, "shop_pgdata") && find(w.volumes, "shop_pgdata")->data(0, List::Sub).toString().startsWith("2 snapshots"));
        picture(&w, "volumes");
        hit(w.volumes, "grafana", "camera");
        QTRY_VERIFY(service->snapped.contains("POST /_cr8/snapshots"));
        hit(w.volumes, "shop_pgdata", "back");
        auto *all = listIn(dialog("snapshots"));
        picture(dialog("snapshots"), "snapshots");
        all->hit(static_cast<Row *>(all->topLevelItem(0)), "link Go back"); // the newest is at the top
        QTRY_VERIFY(service->snapped.last().startsWith("POST /_cr8/snapshots/shop_pgdata/20261229") && service->snapped.last().endsWith("/restore"));
    }

    void backups() {
        auto &w = *made;
        w.go(Window::Volumes);
        QTRY_VERIFY(w.volumes->topLevelItemCount());
        button(&w, "Backups")->click();
        QTRY_VERIFY(dialog("backups"));
        QVERIFY(says(dialog("backups"), "On. The next round"));
        QCOMPARE(find(listIn(dialog("backups")), "grafana")->data(0, List::Sub), "Failed: No space left on device");
        picture(dialog("backups"), "backups");
        find(listIn(dialog("backups")), "grafana")->setCheckState(0, Qt::Unchecked);
        button(dialog("backups"), "Save")->click();
        QTRY_VERIFY(!service->saves.isEmpty() && !dialog("backups"));
        QVERIFY(service->saves[0].contains(R"("Skip":["grafana","old_backup"])"));
        button(&w, "Backups")->click();
        QTRY_VERIFY(dialog("backups"));
        hit(listIn(dialog("backups")), "shop_pgdata", "link Put back");
        QTRY_VERIFY(dialog("restore") && listIn(dialog("restore"))->topLevelItemCount() > 1);
        picture(dialog("restore"), "restore");
        auto *files = listIn(dialog("restore"));
        files->hit(static_cast<Row *>(files->topLevelItem(1)), "link Put back");
        QTRY_VERIFY(service->saves.last().startsWith("POST /_cr8/backups/restore"));
    }

    void filesInAVolume() {
        auto &w = *made;
        w.go(Window::Volumes);
        QTRY_VERIFY(find(w.volumes, "shop_pgdata"));
        clickInRow(w.volumes, find(w.volumes, "shop_pgdata"), 0);
        QTRY_VERIFY(w.files->isVisible() && w.files->topLevelItemCount() == 7);
        QCOMPARE(w.files->topLevelItem(0)->text(0), "base & more"); // folders first
        w.files->setCurrentItem(find(w.files, "postgresql.conf"));
        QTRY_VERIFY(w.preview->isVisible() && w.preview->toPlainText().contains("max_connections"));
        picture(&w, "files-preview");
        const QString copy = scratch.filePath("copied.conf");
        w.pickFile = [&](const QString &, const QString &, const QString &) { return copy; };
        hit(w.files, "postgresql.conf", "save");
        QTRY_VERIFY([&] { QFile f(copy); return f.open(QIODevice::ReadOnly) && f.readAll().startsWith("# postgresql.conf"); }());
        w.files->setCurrentItem(find(w.files, "dump.bin"));
        QTRY_VERIFY(w.preview->toPlainText().contains("not a text file"));
        hit(w.files, "base & more", "right");
        QTRY_VERIFY(says(&w, "This folder is empty") && says(&w, "/base & more"));
        button(&w, "Up")->click();
        QTRY_VERIFY(find(w.files, "pg_wal"));
        hit(w.files, "pg_wal", "right");
        QTRY_VERIFY(says(&w, "No such file or directory"));
    }

    void networks() {
        auto &w = *made;
        w.go(Window::Networks);
        QTRY_VERIFY(find(w.networks, "shop-db") && find(w.networks, "shop-db")->text(1) == "10.210.1.4");
        QCOMPARE(find(w.networks, "vault")->text(2), "Only itself");
        picture(&w, "networks");
        confirm("Delete");
        button(&w, "Delete unused")->click();
        QTRY_COMPARE(service->asked.size(), 2);
        QVERIFY(service->asked.join(' ').contains("/networks/old_default") && service->asked.join(' ').contains("/networks/vault"));
        service->asked.clear();
        confirm("Cancel");
        hit(w.networks, "shop_default", "trash");
        QVERIFY(service->asked.isEmpty());
        // Its containers are disconnected first.
        confirm("Disconnect and delete");
        hit(w.networks, "shop_default", "trash");
        QTRY_COMPARE(service->asked.size(), 5);
        QVERIFY(service->asked[0].contains("/disconnect") && service->asked[4].startsWith("DELETE"));
    }

    void makingANetwork() {
        auto &w = *made;
        w.go(Window::Networks);
        QTRY_VERIFY(find(w.networks, "vault"));
        button(&w, "New network")->click();
        auto *d = dialog("network");
        QVERIFY(d->findChild<QLineEdit *>("range")->placeholderText().contains("10.210.4.0/24")); // the first free one
        d->findChild<QLineEdit *>("name")->setText("mine");
        d->findChild<QLineEdit *>("range")->setText("10.210.3.128/25");
        button(d, "Create")->click();
        QVERIFY(says(d, "The network vault already uses 10.210.3.0/24") && service->asked.isEmpty());
        d->findChild<QLineEdit *>("range")->setText("10.50.0.0/24");
        for (auto *t : d->findChildren<QCheckBox *>()) if (t->text() == "cache") t->click();
        picture(d, "network-new");
        button(d, "Create")->click();
        QTRY_COMPARE(service->asked.size(), 2);
        QVERIFY(service->asked[0].contains(R"("Subnet":"10.50.0.0/24")") && service->asked[1].startsWith("POST /networks/mine/connect"));
    }

    void connectingToANetwork() {
        auto &w = *made;
        w.go(Window::Networks);
        QTRY_VERIFY(find(w.networks, "vault"));
        hit(w.networks, "vault", "plus");
        auto *d = dialog("connect-network");
        QVERIFY(!button(d, "Connect")->isEnabled());
        for (auto *t : d->findChildren<QCheckBox *>()) if (t->text() == "shop-db") t->click();
        d->findChild<QLineEdit *>("aliases")->setText("store, sql");
        d->findChild<QLineEdit *>("address")->setText("10.9.9.9");
        button(d, "Connect")->click();
        QVERIFY(says(d, "is not an address in this network"));
        d->findChild<QLineEdit *>("address")->setText("10.210.3.9");
        picture(d, "network-connect");
        button(d, "Connect")->click();
        QTRY_COMPARE(service->asked.size(), 1);
        QVERIFY(service->asked[0].contains(R"("Aliases":["store","sql"])") && service->asked[0].contains(R"("IPv4Address":"10.210.3.9")"));
    }

    // Opens a part of the networks page.
    void openTab(const QString &name) {
        for (auto *b : made->findChildren<QPushButton *>()) if (b->isCheckable() && b->isVisible() && b->text().startsWith(name) && b->text() != "Networks") b->click();
    }

    void publishedPorts() {
        auto &w = *made;
        w.go(Window::Networks);
        QTRY_VERIFY(find(w.networks, "shop-db"));
        openTab("Published ports");
        QTRY_VERIFY(find(w.ports, "3000") && find(w.ports, "5432")->text(3) == "Every computer");
        picture(&w, "ports");
        w.findChild<QLineEdit *>("port")->setText("5432");
        button(&w, "What uses it?")->click();
        QTRY_VERIFY(says(&w, "Port 5432 is used by postgres."));
        confirm("Only this computer");
        w.ports->hit(static_cast<Row *>(w.ports->findItems("shop-web", Qt::MatchExactly, 2).value(0)), "lock");
        QTRY_VERIFY(!service->edited.isNull());
        QCOMPARE(service->edited["PortBindings"]["3000/tcp"][0]["HostIp"], "127.0.0.1");
    }

    void names() {
        auto &w = *made;
        w.go(Window::Networks);
        QTRY_VERIFY(find(w.networks, "shop-db"));
        openTab("Names");
        confirm("Use port 8000"); // because 80 is taken
        button(&w, "Turn on names")->click();
        QTRY_VERIFY(w.names->isVisible() && w.names->topLevelItemCount() == 3);
        QVERIFY(service->named.endsWith("on=1&port=8000"));
        picture(&w, "names");
        QUrl opened;
        w.openLink = [&](const QUrl &u) { opened = u; };
        w.names->hit(static_cast<Row *>(w.names->findItems("shop-web", Qt::MatchExactly, 1).value(0)), "globe");
        QCOMPARE(opened, QUrl("http://web.shop.localhost:8000"));
    }

    void networkCheck() {
        auto &w = *made;
        w.go(Window::Networks);
        QTRY_VERIFY(find(w.networks, "shop-db"));
        openTab("Check");
        QTRY_VERIFY(says(&w, "10.210.1.0/24 is also at utun4")); // a VPN with the same addresses
        button(&w, "Change addresses")->click();
        QCOMPARE(dialog("move-network")->findChild<QLineEdit *>("range")->text(), "10.210.4.0/24");
        button(dialog("move-network"), "Change")->click();
        QTRY_VERIFY(service->asked.size() == 1 && !dialog("move-network"));
        QVERIFY(service->asked[0].startsWith("POST /_cr8/networks/move"));

        const auto test = [&](const char *a, const char *b) {
            w.findChild<QComboBox *>("testFrom")->setCurrentText(a);
            w.findChild<QComboBox *>("testTo")->setCurrentText(b);
            w.findChild<QPushButton *>("test")->click();
        };
        test("shop-web", "cache");
        QTRY_VERIFY(says(&w, "shop-web and cache have no network in common"));
        inside = "   0: 0100007F:1538 00000000:0000 0A 0\n";
        test("shop-web", "shop-db");
        QTRY_VERIFY(says(&w, "only listens on 127.0.0.1"));
        inside = "   0: 00000000:1538 00000000:0000 0A 0\n", tried = "open\n";
        test("shop-web", "shop-db");
        QTRY_VERIFY(says(&w, "It works: shop-web reaches db:5432"));
        picture(&w, "network-check");
    }

    void devices() {
        auto &w = *made;
        w.go(Window::Devices);
#ifdef Q_OS_WIN
        QVERIFY(!w.devices->isVisible()); // not possible there yet
#else
        QTRY_COMPARE(w.devices->topLevelItemCount(), 3);
        QCOMPARE(find(w.devices, "zigbee")->text(1), "grafana, worker");
        picture(&w, "devices");
        hit(w.devices, "zigbee", "network");
        find(listIn(dialog("device")), "worker")->setCheckState(0, Qt::Unchecked);
        find(listIn(dialog("device")), "shop-web")->setCheckState(0, Qt::Checked);
        picture(dialog("device"), "device");
        button(dialog("device"), "Save")->click();
        QTRY_COMPARE(service->plugged.size(), 2);
        QVERIFY(service->plugged.contains("POST /_cr8/devices/zigbee/connect?container=shop-web") && service->plugged.contains("POST /_cr8/devices/zigbee/disconnect?container=worker"));
        QTRY_VERIFY(!dialog("device"));
        service->plugged.clear();
        hit(w.devices, "Arduino Uno", "link Share");
        find(listIn(dialog("device")), "grafana")->setCheckState(0, Qt::Checked);
        button(dialog("device"), "Share")->click();
        QTRY_COMPARE(service->plugged.size(), 2);
        QVERIFY(service->plugged[0].startsWith("POST /_cr8/devices?id=usb%3A2341"));
#endif
    }

    void connectingGitHub() {
        auto &w = *made;
        w.go(Window::GitHub);
        auto *link = w.findChild<QPushButton *>("connect");
        QTRY_VERIFY(link->isVisible());
        QTest::qWait(100); // for the first answer about the login
        link->click();
        hear("{\"code\":\"ABCD-1234\",\"page\":\"https://github.com/login/device\"}"); // Qt cannot read this file with // in a raw string
        QCOMPARE(ran.last(), "github login --format json --browser");
        QVERIFY(says(&w, "ABCD-1234"));
        picture(&w, "github-code");
        github["user"] = "me";
        end(true, "{}");
        QTRY_VERIFY(find(w.repos, "me/site"));
        button(&w, "Disconnect")->click();
        QTRY_VERIFY(link->isVisible());
        button(&w, "Use an access token")->click();
        auto *d = dialog("token");
        QCOMPARE(d->findChild<QLineEdit *>()->echoMode(), QLineEdit::Password);
        d->findChild<QLineEdit *>()->setText("secret");
        button(d, "Connect")->click();
        QCOMPARE(ran.last(), "github login --format json --token-stdin"); // and the token is not on the command line
        QCOMPARE(typed, "secret");
    }

    void repositories() {
        auto &w = *made;
        github["user"] = "me";
        w.go(Window::GitHub);
        QTRY_VERIFY(find(w.repos, "me/shop"));
        const auto links = [&](const char *name) { return find(w.repos, name)->data(2, List::Links).toStringList(); };
        QCOMPARE(links("me/shop"), QStringList{"Build and run"});
        QCOMPARE(links("me/blog"), QStringList{"Build and run"}); // no Dockerfile, but Cr8 can write one
        QVERIFY(links("me/notepad").isEmpty()); // a desktop program
        picture(&w, "github");
        hit(w.repos, "me/shop", "link Build and run");
        QTRY_COMPARE(ran.last(), "github run me/shop");
        QVERIFY(ran.contains("github folder /home/me/code"));
        end(false, "cr8: service web: the command 'npm ci' returned a non-zero code: 1\n");
        QTRY_COMPARE(find(w.repos, "me/shop")->text(1), "Failed");
        QCOMPARE(links("me/shop"), QStringList{"Try again"});
        github["places"] = QJsonObject{{"me/shop", "/home/me/code/shop"}};
        hit(w.repos, "me/shop", "link Try again");
        QTRY_COMPARE(find(w.repos, "me/shop")->text(1), "Working");
        end(true, "me/shop runs: http://localhost:3000\n");
        QTRY_COMPARE(find(w.repos, "me/shop")->text(1), "Running");
    }
};

QTEST_MAIN(WindowTest)
#include "window_test.moc"
