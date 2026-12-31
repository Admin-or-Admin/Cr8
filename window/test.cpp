// Checks the window against a stand-in service with sample data, so it runs on every system without Docker.
//   window-test [FOLDER]         also saves pictures of the pages; CR8_DARK=1 makes them dark, CR8_FONT=20 the letters large
//   window-test --real FOLDER    uses the service at CR8_SOCKET instead, which must have a running container called web
#include "window.h"
#include <cstdio>

static int failures = 0;
static void check(bool ok, const char *what) {
    if (!ok) failures++;
    std::printf("%s window: %s\n", ok ? "PASS" : "FAIL", what); // Qt's own output can end up in the system journal
    std::fflush(stdout); // so that a crash does not swallow the last lines
}

static bool waitFor(const std::function<bool()> &ready) {
    QElapsedTimer t;
    for (t.start(); t.elapsed() < 10000;) {
        QCoreApplication::processEvents(QEventLoop::AllEvents, 50);
        if (ready()) return true;
        QThread::msleep(10);
    }
    return false;
}

// Answers like the Cr8 service, over a socket or a Windows pipe as the real one does.
class FakeService : public QLocalServer {
public:
    bool stopped = false;
    bool windows = false; // answers about settings as for Windows containers
    QByteArray sent; // the body of the last request
    QJsonDocument edited, changed;
    QStringList snapped{""};
    QStringList asked; // what was done to networks
    QStringList saves; // backups
    QStringList plugged; // devices
    QString whole; // the path with what follows it
    QStringList cleared; // logs
    QString named; // how names were turned on
    double said = 0; // what went between the containers
    FakeService() {
        listen(QString("cr8-window-test-%1").arg(QCoreApplication::applicationPid()));
        connect(this, &QLocalServer::newConnection, this, [this] {
            auto *s = nextPendingConnection();
            connect(s, &QLocalSocket::disconnected, s, &QObject::deleteLater);
            connect(s, &QLocalSocket::readyRead, this, [this, s, in = QByteArray()]() mutable {
                in += s->readAll();
                static const QRegularExpression length("content-length: (\\d+)", QRegularExpression::CaseInsensitiveOption);
                for (qsizetype end; (end = in.indexOf("\r\n\r\n")) >= 0;) {
                    const auto size = length.match(QString::fromLatin1(in.left(end))).captured(1).toInt();
                    if (in.size() < end + 4 + size) return;
                    const auto line = in.left(in.indexOf("\r\n")).split(' ');
                    sent = in.mid(end + 4, size);
                    in.remove(0, end + 4 + size);
                    if (line[1].startsWith("/_cr8/names?")) named = QString::fromUtf8(line[1]);
                    whole = QString::fromUtf8(line[1]);
                    answer(s, line[0], QString::fromUtf8(line[1]).section('?', 0, 0), QUrlQuery(QString::fromUtf8(line[1]).section('?', 1)).queryItemValue("path", QUrl::FullyDecoded));
                }
            });
        });
    }

private:
    static QJsonObject container(const char *name, const char *image, const char *state, const char *status, int port, const char *project = "", const char *volume = "") {
        const QString n = name, short_ = n.section('-', 1), ip = n == "shop-web" ? "10.210.1.2" : n == "shop-api" ? "10.210.1.3" : n == "shop-db" ? "10.210.1.4" : n == "grafana" ? "10.210.0.2" : n == "cache" ? "10.210.0.3" : "";
        const int inside = n == "shop-db" ? 5432 : n == "cache" ? 6379 : port;
        const QJsonObject nets{{*project ? "shop_default" : "bridge", QJsonObject{{"IPAddress", ip}, {"Aliases", *project ? QJsonArray{n, short_} : QJsonArray()}}}};
        return {{"HostConfig", QJsonObject{{"NetworkMode", *project ? "shop_default" : "default"}}}, {"NetworkSettings", QJsonObject{{"Networks", nets}}}, {"Id", QString(QByteArray(name).toHex()).leftJustified(64, '0')}, {"Names", QJsonArray{QString("/") + name}}, {"Image", image}, {"ImageID", QString("sha256:") + image}, {"State", state}, {"Status", status},
            {"Ports", port ? QJsonArray{QJsonObject{{"IP", n == "shop-web" ? "127.0.0.1" : "0.0.0.0"}, {"PrivatePort", inside}, {"PublicPort", port}, {"Type", "tcp"}}} : QJsonArray()}, {"Mounts", *volume ? QJsonArray{QJsonObject{{"Name", volume}}} : QJsonArray()},
            {"Labels", *project ? QJsonObject{{"com.docker.compose.project", project}, {"com.docker.compose.service", QString(name).section('-', 1)}, {"com.docker.compose.project.working_dir", QString("/home/me/code/") + project}} : QJsonObject()}};
    }
    static QJsonObject image(const char *name, double size, int days) {
        return {{"Id", QString("sha256:") + name}, {"RepoTags", *name ? QJsonArray{name} : QJsonArray()}, {"Size", size}, {"Created", QDateTime::currentSecsSinceEpoch() - (days + 30) * 86400}, {"LastUsed", QDateTime::currentSecsSinceEpoch() - days * 86400}};
    }
    static QJsonObject junk(const char *kind, const char *name, double size, int days = 0) { return {{"kind", kind}, {"id", name}, {"name", name}, {"size", size}, {"used", days ? QDateTime::currentSecsSinceEpoch() - days * 86400 : 0}}; }

    void answer(QLocalSocket *s, const QByteArray &method, const QString &path, const QString &inside) {
        const auto say = [s](const QJsonDocument &d, int code = 200) {
            const auto body = d.toJson(QJsonDocument::Compact);
            s->write("HTTP/1.1 " + QByteArray::number(code) + " X\r\nContent-Length: " + QByteArray::number(body.size()) + "\r\n\r\n" + body);
        };
        const auto object = [&](const QJsonObject &o, int code = 200) { say(QJsonDocument(o), code); };
        const auto list = [&](const QJsonArray &a) { say(QJsonDocument(a)); };
        if (method == "POST" && path.endsWith("/stop")) {
            stopped = true;
            return QTimer::singleShot(400, s, [=] { say(QJsonDocument(QJsonObject())); });
        }
        if (path.startsWith("/_cr8/devices") && method != "GET") return plugged << method + ' ' + whole, object({{"Name", "arduino-uno"}});
        if (path == "/_cr8/devices") return object({{"Devices", QJsonArray{QJsonObject{{"Id", "usb:1a86:55d4:1"}, {"Name", "zigbee"}, {"Title", "SONOFF Zigbee 3.0 USB Dongle Plus"}, {"Kind", "serial port"}, {"Here", true}, {"Containers", QJsonArray{QJsonObject{{"Name", "grafana"}}, QJsonObject{{"Name", "worker"}}}}}, QJsonObject{{"Id", "usb:0781:5567:2"}, {"Name", "photos"}, {"Title", "SanDisk Cruzer Blade"}, {"Kind", "drive"}, {"Here", false}, {"Containers", QJsonArray{QJsonObject{{"Name", "shop-web"}}}}}}}, {"Free", QJsonArray{QJsonObject{{"Id", "usb:2341:0043:3"}, {"Title", "Arduino Uno"}, {"Kind", "serial port"}}}}});
        if (path.startsWith("/_cr8/backups") && method != "GET") return saves << method + ' ' + path + ' ' + inside + ' ' + sent, object({});
        if (path == "/_cr8/backups/files") return list({QJsonObject{{"File", "shop_pgdata 2026-12-30 02.00.00 UTC.tar.gz"}, {"Size", 84e6}}, QJsonObject{{"File", "shop_pgdata 2026-12-29 02.00.00 UTC.tar.gz"}, {"Size", 82e6}}});
        if (path == "/_cr8/backups") return object({{"On", true}, {"Folder", "/Volumes/Backup"}, {"Every", 24}, {"Keep", 7}, {"Next", 1798682400}, {"Busy", ""}, {"Problem", ""}, {"Volumes", QJsonArray{QJsonObject{{"Name", "shop_pgdata"}, {"At", 1798596000}, {"Count", 7}, {"Size", 584e6}}, QJsonObject{{"Name", "grafana"}, {"Problem", "No space left on device"}, {"Count", 1}, {"Size", 2e6}, {"At", 1798509600}}, QJsonObject{{"Name", "old_backup"}, {"Skip", true}}}}});
        if (path.startsWith("/_cr8/snapshots") && method != "GET") return snapped << method + " " + path, object({{"Id", "1"}});
        if (path == "/_cr8/snapshots") return list({QJsonObject{{"Id", "20261229140000"}, {"Name", "before the migration"}, {"Volume", "shop_pgdata"}, {"Created", QDateTime::currentSecsSinceEpoch() * 1e9 - 7200e9}, {"Size", 612e6}, {"New", 9.4e6}}, QJsonObject{{"Id", "20261228090000"}, {"Name", ""}, {"Volume", "shop_pgdata"}, {"Created", QDateTime::currentSecsSinceEpoch() * 1e9 - 100000e9}, {"Size", 598e6}, {"New", 598e6}}});
        if (path == "/_cr8/settings" && method == "POST") return changed = QJsonDocument::fromJson(sent), object({});
        if (path == "/_cr8/settings" && windows) return object({{"storage", "C:\\ProgramData\\Cr8"}, {"temp", QJsonValue()}, {"used", 21.4e9}, {"free", 310e9}});
        if (path == "/_cr8/settings") return object({{"storage", "/Volumes/SSD/Cr8"}, {"temp", QJsonValue()}, {"folders", QJsonArray{"/Users", "/Volumes"}}, {"memory", 4294967296.0}, {"macMemory", 17179869184.0}, {"cpus", 6}, {"macCpus", 8}, {"used", 21.4e9}, {"free", 310e9}});
        if ((path.startsWith("/networks/") || path == "/_cr8/networks/move") && method != "GET") return asked << method + ' ' + path + ' ' + sent, object({{"Id", "new"}}, path.endsWith("/create") ? 201 : 200);
        if (path == "/networks") {
            const auto net = [](const char *name, const char *subnet, bool closed = false, const char *project = "") { return QJsonObject{{"Name", name}, {"Id", QString("id-") + name}, {"Driver", "bridge"}, {"Internal", closed}, {"IPAM", QJsonObject{{"Config", *subnet ? QJsonArray{QJsonObject{{"Subnet", subnet}}} : QJsonArray()}}}, {"Labels", *project ? QJsonObject{{"com.docker.compose.project", project}} : QJsonObject()}}; };
            return list({net("bridge", "10.210.0.0/24"), net("host", ""), net("none", ""), net("shop_default", "10.210.1.0/24", false, "shop"), net("old_default", "10.210.2.0/24"), net("vault", "10.210.3.0/24", true)});
        }
        if (path == "/_cr8/names") {
            if (method == "POST" && !named.contains("port=")) return object({{"message", "Port 80 is used by nginx. Choose another one, for example: cr8 names on --port 8000"}}, 409);
            const auto one = [](const char *id, const char *name, const QJsonArray &names, int port) { return QJsonObject{{"Id", id}, {"Container", name}, {"Names", names}, {"Port", port ? QJsonValue(port) : QJsonValue()}, {"Url", "http://" + names[0].toString() + ":8000"}}; };
            const bool on = named.contains("on=1") && named.contains("port=8000");
            return object({{"On", on}, {"Port", 8000}, {"Problem", ""}, {"Containers", QJsonArray{one("1", "shop-web", {"web.shop.localhost", "shop-web.localhost"}, 3000), one("2", "grafana", {"grafana.localhost"}, 3000), one("3", "worker", {"worker.localhost"}, 0)}}});
        }
        if (path.endsWith("/edit")) return edited = QJsonDocument::fromJson(sent), object({});
        if (method == "DELETE" && path.endsWith("/logs")) return cleared << path, object({});
        if (method != "GET") return object({{"message", "the sample service cannot do that"}}, 500);
        if (path == "/containers/json") return list({container("shop-web", "shop/frontend:2.4", "running", "Up 2 hours (healthy)", 3000, "shop"), container("shop-api", "shop/api:2.4", "running", "Up 2 hours (unhealthy)", 8080, "shop"),
            container("shop-db", "postgres:17-alpine", "running", "Up 2 hours (healthy)", 5432, "shop", "shop_pgdata"), container("shop-worker", "shop/api:2.4", "exited", "Exited (1) 4 minutes ago", 0, "shop"),
            container("grafana", "grafana/grafana:12.1.0", stopped ? "exited" : "running", stopped ? "Exited (0) 1 second ago" : "Up 3 days", stopped ? 0 : 3001, "", "grafana"), container("cache", "redis:8", "running", "Up 9 seconds (health: starting)", 6379)});
        if (path == "/images/json") return list({image("shop/frontend:2.4", 412e6, 0), image("shop/api:2.4", 268e6, 0), image("postgres:17-alpine", 278e6, 20), image("grafana/grafana:12.1.0", 733e6, 45), image("redis:8", 71e6, 200), image("", 1.31e9, 3)});
        if (path == "/volumes") return object({{"Volumes", QJsonArray{QJsonObject{{"Name", "shop_pgdata"}}, QJsonObject{{"Name", "grafana"}}, QJsonObject{{"Name", "old_backup"}}}}});
        if (path == "/_cr8/volumes/files") {
            const auto now = QDateTime::currentSecsSinceEpoch();
            const auto file = [&](const char *name, const char *kind, double size, int minutes, const char *link = "") { return QJsonObject{{"Name", name}, {"Kind", kind}, {"Size", size}, {"Changed", now - minutes * 60}, {"Link", link}}; };
            if (inside == "base & more") return object({{"Files", QJsonArray()}, {"More", false}});
            if (!inside.isEmpty()) return object({{"message", "gone: No such file or directory"}}, 409);
            return object({{"More", false}, {"Files", QJsonArray{file("postgresql.conf", "file", 29841, 9000), file("base & more", "folder", 4096, 20), file("PG_VERSION", "file", 3, 90000), file("pg_wal", "folder", 4096, 2), file("current", "link", 7, 90, "../../etc/passwd"), file("dump.bin", "file", 48.2e6, 700), file(".s.PGSQL.5432", "other", 0, 5)}}});
        }
        if (path == "/_cr8/volumes/file") {
            const QByteArray body = inside == "dump.bin" ? QByteArray("a\0b", 3) : "# " + inside.toUtf8() + "\nmax_connections = 100\nshared_buffers = 128MB\n";
            s->write("HTTP/1.1 200 OK\r\nContent-Length: " + QByteArray::number(body.size()) + "\r\n\r\n" + body);
            return;
        }
        if (path == "/version") return object({{"Version", "29.10.2"}, {"Os", "linux"}});
        if (path == "/_cr8/ready") return object({{QString(QByteArray("shop-web").toHex()).leftJustified(64, '0'), 4200}});
        if (path == "/_cr8/junk") return list({junk("image", "untagged image", 1.31e9, 45), junk("build cache", "everything not in use", 2.87e9, 2), junk("volume", "old_backup", 640e6), junk("container", "shop-worker", 88e6, 12)});
        if (path == "/_cr8/why") return object({{"phases", QJsonArray{QJsonArray{310, "from created to started"}, QJsonArray{12400, "from started to healthy"}}}, {"gaps", QJsonArray{QJsonArray{8200, "npm install", "added 212 packages"}}}, {"findings", QJsonArray{"It installs packages every time it starts."}}});
        if (path == "/_cr8/traffic") {
            const auto id = [](const char *name) { return QString(QByteArray(name).toHex()).leftJustified(64, '0'); };
            said += 4000;
            return list({QJsonArray{id("shop-web"), "10.0.0.2:4000", id("shop-api"), 8080, said, said * 9}, QJsonArray{id("shop-api"), "10.0.0.3:4000", id("shop-db"), 5432, said, 100}});
        }
        if (path == "/_cr8/status") return object({{"Attached", false}});
        if (path.endsWith("/stats")) return object({{"cpu_stats", QJsonObject{{"cpu_usage", QJsonObject{{"total_usage", 5e7}}}, {"system_cpu_usage", 1e9}, {"online_cpus", 4}}}, {"memory_stats", QJsonObject{{"usage", 182e6}}}});
        if (path.startsWith("/containers/") && path.endsWith("/json")) return object({{"Id", path.section('/', 2, 2)}, {"Name", "/shop-web"}, {"Image", "sha256:1"}, {"Path", "node"}, {"Args", QJsonArray{"server.js"}},
            {"State", QJsonObject{{"Running", true}}}, {"Mounts", QJsonArray{QJsonObject{{"Type", "bind"}, {"Source", "/home/me/site"}, {"Destination", "/site"}, {"RW", false}}, QJsonObject{{"Type", "volume"}, {"Name", "cache"}, {"Destination", "/var/cache"}, {"RW", true}}}},
            {"HostConfig", QJsonObject{{"RestartPolicy", QJsonObject{{"Name", "always"}}}, {"PortBindings", QJsonObject{{"3000/tcp", QJsonArray{QJsonObject{{"HostIp", ""}, {"HostPort", "3000"}}}}, {"9229/tcp", QJsonArray{QJsonObject{{"HostIp", "127.0.0.1"}, {"HostPort", "9229"}}}}}}}},
            {"Config", QJsonObject{{"Tty", true}, {"Image", "shop/frontend:2.4"}, {"Labels", QJsonObject{{"com.docker.compose.project", "shop"}}}, {"Env", QJsonArray{"PATH=/bin", "API=http://api:8080?a=b"}}}}});
        if (path.startsWith("/images/")) return object({{"Config", QJsonObject{{"Env", QJsonArray{"PATH=/bin"}}, {"ExposedPorts", QJsonObject{{"80/tcp", QJsonObject()}}}}}});
        s->write("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n"); // a stream that stays open
        if (path.endsWith("/logs")) s->write("2026-12-28T10:02:11Z starting\n2026-12-28T10:02:12Z WARN pool size not set\n2026-12-28T10:02:13Z listening on 3000\n2026-12-28T10:05:40Z ERROR payment timed out\n");
    }
};

int main(int argc, char **argv) {
    QApplication app(argc, argv);
    const auto state = [](const char *s, const char *status) { return stateOf({{"State", s}, {"Status", status}}); };
    check(state("running", "Up 2 s (health: starting)") == "Starting" && state("running", "Up 2 s") == "Running" && state("running", "Up 1 s (unhealthy)") == "Unhealthy", "states of running containers");
    check(state("exited", "Exited (143) 1 s ago") == "Stopped" && state("exited", "Exited (1) 1 s ago") == "Failed, exit code 1", "states of ended containers");
    const auto p = parsePort("0.0.0.0:53:54/udp");
    check(p && p->ip == "0.0.0.0" && p->host == "53" && p->inside == "54/udp" && parsePort("1:2")->ip == "127.0.0.1" && !parsePort("80") && !parsePort("a:b") && parsePort("[::1]:80:80")->ip == "::1", "ports");
    check(sinceOf({{"Status", "Up 2 hours (healthy)"}}) == "2 hours" && sinceOf({{"Status", "Exited (0) 3 days ago"}}) == "3 days ago" && sinceOf({{"Status", "Created"}}).isEmpty(), "how long ago");
    const auto range = [](const char *s) { return *parseRange(s); };
    check(range("10.5.3.9/16").text() == "10.5.0.0/16" && range("10.0.0.0/8").overlaps(range("10.210.0.0/24")) && !range("10.210.0.0/24").overlaps(range("10.210.1.0/24")) && !parseRange("10.0.0.0") && !parseRange("10.0.0/24") && !parseRange("10.0.0.0/33") && !parseRange("300.0.0.0/8"), "address ranges");
    const auto ways = [](const char *text) { QStringList out; for (const auto &r : routesIn(text)) out << r.text() + ' ' + r.from; return out.join(", "); };
    check(ways("Routing tables\n\nInternet:\nDestination        Gateway            Flags               Netif Expire\n0/1                10.8.0.1           UGScg               utun4\ndefault            192.168.1.254      UGScg                 en0\n10/8               utun4              USc                 utun4\n127                127.0.0.1          UCS                   lo0\n127.0.0.1          127.0.0.1          UH                    lo0\n128.0/1            10.8.0.1           UGSc                utun4\n169.254            link#11            UCS                   en0      !\n192.168.1          link#11            UCS                   en0      !\n5.6.7.8            192.168.1.254      UGHS                  en0\n224.0.0/4          link#11            UmCS                  en0      !\n") == "10.0.0.0/8 utun4, 192.168.1.0/24 en0, 5.6.7.8/32 en0", "routes of macOS");
    check(ways("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\nwlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\ntun0\t0000080A\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\ncr8-0123456789a\t0000D20A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n") == "10.8.0.0/16 tun0", "routes of Linux, without our own");
    check(ways("Active Routes:\r\nNetwork Destination        Netmask          Gateway       Interface  Metric\r\n          0.0.0.0          0.0.0.0      192.168.1.1     192.168.1.20     25\r\n       172.31.0.0      255.255.0.0         On-link       172.31.0.9    281\r\n") == "172.31.0.0/16 172.31.0.9", "routes of Windows");
    check(freeRange({range("10.210.0.0/23")}) == "10.210.2.0/24" && freeRange({range("10.0.0.0/8")}) == "172.31.0.0/24" && freeRange({range("0.0.0.0/0")}).isEmpty(), "the first free range");
    check(listenersIn("  sl  local_address rem_address   st\n   0: 0100007F:0BB8 00000000:0000 0A 0\n   1: 00000000:1F90 00000000:0000 0A 0\n   2: 0B00007F:9C40 00000000:0000 0A 0\n   3: 0200D20A:0050 0300D20A:9C41 01 0\n   0: 00000000000000000000000001000000:1538 00000000000000000000000000000000:0000 0A 0\n   1: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 0\n   2: 0000000000000000FFFF00000100007F:0051 00000000000000000000000000000000:0000 0A 0\n") == QMap<int, bool>{{3000, false}, {8080, true}, {5432, false}, {80, true}, {81, false}}, "what listens in a container, and for whom");
    LogMerge merge;
    merge.add("a", "2026-01-01T00:00:01Z one\n2026-01-01T00:00:03Z thr");
    merge.add("b", "2026-01-01T00:00:02Z two\n");
    merge.add("a", "ee\n");
    const auto told = [&] { QString all; for (const auto &l : merge.take()) all += l.from + ':' + l.text + ' '; return all; };
    check(told() == "a:one b:two a:three ", "puts the lines of several logs in order");
    merge.again("a");
    merge.add("a", "2026-01-01T00:00:03Z three\n2026-01-01T00:00:04Z four\n");
    check(told() == "a:four ", "shows no line twice after a restart");
    LogReader log(false);
    const QByteArray raw("\x01\0\0\0\0\0\0\x03h\xc3\xa9\x02\0\0\0\0\0\0\x07\x1b[1mok\n", 26);
    QString text;
    for (char c : raw) text += log.read(QByteArray(1, c));
    check(text == QString::fromUtf8("h\xc3\xa9") + "ok\n" || text == QString::fromUtf8("h\xc3\xa9\x1b[1mok\n"), "log chunks cut anywhere");
    check(LogReader(true).read("\x1b[31mred\x1b[0m\r\n") == "red\n", "colour codes");

    const bool real = argc > 2 && app.arguments()[1] == "--real";
    QTemporaryDir scratch;
    const QDir out(argc > 1 ? app.arguments().last() : scratch.path());
    out.mkpath(".");
    QApplication::setOrganizationName("Cr8-test");
    QSettings::setPath(QSettings::NativeFormat, QSettings::UserScope, out.path());
    if (const int size = qEnvironmentVariableIntValue("CR8_FONT")) { // for people who need large letters
        QFont large = app.font();
        large.setPointSize(size);
        app.setFont(large);
    }
    if (qEnvironmentVariableIsSet("CR8_DARK")) {
        QPalette dark(QColor(0x2b2d30));
        dark.setColor(QPalette::Base, QColor(0x1e1f22));
        dark.setColor(QPalette::Accent, QColor(0x308cc6));
        app.setPalette(dark);
    }
    const auto says = [](QWidget *in, const char *text) {
        for (auto *l : in->findChildren<QLabel *>()) if (l->text().contains(text)) return true;
        return false;
    };
    FakeService service;
    if (!real) qputenv("CR8_SOCKET", "nothing-here");
    {
        Window lost;
        lost.show();
        if (!real) check(waitFor([&] { return says(&lost, "not answering") && says(&lost, "service does not answer"); }), "says so when there is no service");
    }
    if (!real) qputenv("CR8_SOCKET", service.fullServerName().toUtf8());
    Window w;
    QStringList ran; // commands instead of the real program
    QJsonObject reload, github{{"user", QJsonValue()}, {"folder", QJsonValue()}, {"places", QJsonObject()}, {"browser", true}, {"gh", true}, {"newToken", "https://github.com/settings/tokens/new"}};
    Window::Line hear; // what the last long command says, and how it ends
    Window::Ran end;
    QByteArray typed;
    if (!real) w.streamer = [&](const QStringList &args, const QByteArray &input, Window::Line line, Window::Ran done) {
        ran << args.join(' ');
        typed = input;
        hear = line;
        end = done;
        return [] {};
    };
    w.routes = [](std::function<void(const QString &)> done) { done("default            192.168.1.254      UGScg                 en0\n10.210.1/24        utun4              USc                 utun4\n"); };
    QString inside, tried; // what listens in a container, and how a connection to it goes
    w.pickFolder = [] { return QString("/home/me/code"); };
    if (!real) w.runner = [&](const QStringList &args, Window::Ran done) {
        const QString all = args.join(' ');
        if (args[0] == "github") {
            ran << all;
            if (all.contains("folder")) github["folder"] = args[2];
            if (all.contains("logout")) github["user"] = QJsonValue();
            const auto repo = [](const char *name, const char *about, const char *language, const char *kind, int days, bool closed, const char *with = "") { return QJsonObject{{"Name", name}, {"With", with}, {"About", about}, {"Language", language}, {"Kind", kind}, {"Pushed", QDateTime::currentSecsSinceEpoch() - days * 86400}, {"Private", closed}}; };
            const QJsonArray list{repo("me/shop", "The shop, with its database", "TypeScript", "compose", 1, true), repo("me/site", "My home page", "Go", "dockerfile", 9, false), repo("team/notes", "", "", "", 40, true), repo("team/api", "Orders and payments", "Rust", "compose", 80, true), repo("me/blog", "", "JavaScript", "guess", 90, false, "Node.js in server"), repo("me/notepad", "", "JavaScript", "", 95, false, "a desktop program (Electron)")};
            return QTimer::singleShot(all.contains("repos") ? 400 : 20, &w, [=, &github] { done(true, all.contains("repos") ? QJsonDocument(list).toJson() : QJsonDocument(github).toJson()); });
        }
        if (args[0] == "doctor") return QTimer::singleShot(20, &w, [=] { done(true, "Port 5432 is used by postgres.\n"); });
        if (all == "upgrade --json") return QTimer::singleShot(20, &w, [=] { done(true, R"([{"Name":"shop-web","Image":"shop/frontend:2.4","State":"newer","Before":null},{"Name":"shop-db","Image":"postgres:17-alpine","State":"newest","Before":{"At":1798452000,"Volumes":["shop_pgdata"]}},{"Name":"grafana","Image":"grafana/grafana:12.1.0","State":"unknown","Problem":"docker.io says you have reached its download limit","Before":null}])"); });
        if (args[0] == "exec") return ran << all, QTimer::singleShot(20, &w, [=, &inside, &tried] { done(true, (all.contains("/proc/net/tcp") ? inside : tried).toUtf8()); });
        if (!all.contains("--status")) ran << all;
        if (all == "create --options") return QTimer::singleShot(20, &w, [=] { done(true, R"([{"Group":"General","Option":"-i, --interactive","About":"Keeps the input open","Engines":"linux windows"},{"Group":"General","Option":"-t, --tty","About":"Gives the program a terminal","Engines":"linux windows"},{"Group":"Memory and processors","Option":"-m, --memory 512m","About":"The most memory it may use","Engines":"linux windows"},{"Group":"Memory and processors","Option":"--gpus all","About":"Gives it graphics cards","Engines":""}])"); });
        if (args[0] == "init") return QTimer::singleShot(20, &w, [=] { done(true, all.contains("--print") ? "Found Node.js in server.\n\n---- server/Dockerfile ----\nFROM node:22\n" : "Wrote server/Dockerfile, compose.yaml\n"); });
        if (all.contains(" -d ")) reload = {{"Project", "shop"}, {"On", true}, {"Every", args[args.indexOf("--every") + 1].chopped(1).toDouble()}, {"Last", "web is new in 380 ms"}, {"At", 1798452000}, {"Error", ""}, {"Page", QJsonArray{"3000"}}, {"Pages", QJsonArray{"http://localhost:13000"}}, {"Services", QJsonArray{"web"}}};
        if (all.contains("--stop")) reload["On"] = false;
        QTimer::singleShot(50, &w, [=, &reload] { done(true, QJsonDocument(reload.isEmpty() ? QJsonArray() : QJsonArray{reload}).toJson()); });
    };
    w.show();
    const auto shot = [&](const char *name) { waitFor([t = QDeadlineTimer(400)] { return t.hasExpired(); }); w.grab().save(out.filePath(QString(name) + ".png")); };
    const auto find = [](QTreeWidget *t, const char *name) { return t->findItems(name, Qt::MatchExactly | Qt::MatchRecursive).value(0); };
    const auto press = [&](const QString &text) {
        for (auto *a : w.findChildren<QAction *>()) if (a->text() == text && a->isEnabled()) return a->trigger(), true;
        return false;
    };
    // Clicks a button inside a row, counted from the right.
    const auto clickInRow = [&](List *list, QTreeWidgetItem *i, int fromRight) {
        const QPointF at(list->viewport()->width() - 32 - 32 * fromRight, list->visualItemRect(i).center().y());
        for (auto type : {QEvent::MouseButtonPress, QEvent::MouseButtonRelease}) {
            QMouseEvent e(type, at, list->viewport()->mapToGlobal(at), Qt::LeftButton, type == QEvent::MouseButtonPress ? Qt::LeftButton : Qt::NoButton, Qt::NoModifier);
            QApplication::sendEvent(list->viewport(), &e);
        }
    };
    const auto confirm = [](const QString &button) {
        QTimer::singleShot(300, [=] {
            if (auto *box = QApplication::activeModalWidget()) for (auto *b : box->findChildren<QPushButton *>()) if (b->text() == button) b->click();
        });
    };
    check(waitFor([&] { return find(w.containers, "web"); }), "lists containers");
    shot("list");
    bool apart = true;
    const auto buttons = w.findChild<QWidget *>("side")->findChildren<QPushButton *>();
    // A hidden button has no place in the layout: it keeps the geometry it was made with.
    for (auto *a : buttons) for (auto *b : buttons) apart &= a == b || a->isHidden() || b->isHidden() || !a->geometry().intersects(b->geometry());
    check(apart, "keeps the rows of the sidebar apart");
    if (auto *web = find(w.containers, "web")) web->setSelected(true);
    check(waitFor([&] { return w.log->toPlainText().contains(real ? "hello from web" : "listening on 3000"); }), "shows the log");
    check(waitFor([&] { auto *i = find(w.containers, "web"); return i && i->text(5).endsWith("B"); }), "shows memory use");
    shot("containers");
    if (!real) {
        w.containers->clearSelection();
        find(w.containers, "shop")->setSelected(true);
        check(waitFor([&] { return w.log->toPlainText().count("listening on 3000") == 4; }), "shows the logs of a whole project");
        const QStringList lines = w.log->toPlainText().split('\n', Qt::SkipEmptyParts);
        bool sorted = lines.size() == 16;
        for (int i = 0; i < 16 && sorted; i++) sorted = lines[i].contains(QStringList{"starting", "WARN", "listening", "ERROR"}[i / 4]);
        check(sorted && w.log->toPlainText().contains("api     starting") && w.log->toPlainText().contains("worker  ERROR"), "in the order things happened, each with its container");
        shot("project-log");
        confirm("Clear log");
        for (auto *b : w.findChildren<QPushButton *>()) if (b->toolTip() == "Clear log…") b->click();
        check(waitFor([&] { return service.cleared.size() == 4; }) && w.log->toPlainText().isEmpty(), "clears a log after asking");
        w.containers->clearSelection();
        find(w.containers, "web")->setSelected(true);
        check(waitFor([&] { return w.log->toPlainText().startsWith("2026-12-28T10:02:11Z starting"); }), "goes back to the log of one container");
    }
    if (!real) {
        const auto updates = [&] {
            for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "Updates") b->click();
            waitFor([&] { auto *d = w.findChild<QDialog *>("updates"); return d && static_cast<List *>(d->findChild<QTreeWidget *>())->topLevelItemCount() == 3; });
            return w.findChild<QDialog *>("updates");
        };
        auto *d = updates();
        check(d && find(static_cast<List *>(d->findChild<QTreeWidget *>()), "shop-web")->text(1) == "Newer image", "shows which containers have a newer image");
        shot("list-behind");
        d->grab().save(out.filePath("updates.png"));
        auto *list = static_cast<List *>(d->findChild<QTreeWidget *>());
        ran.clear();
        list->hit(static_cast<Row *>(find(list, "shop-web")), "link Update");
        check(waitFor([&] { return ran.contains("upgrade shop-web"); }), "updates one");
        waitFor([&] { return !w.findChild<QDialog *>("updates"); });
        list = static_cast<List *>(updates()->findChild<QTreeWidget *>());
        confirm("Go back");
        list->hit(static_cast<Row *>(find(list, "shop-db")), "link Go back");
        check(waitFor([&] { return ran.contains("upgrade --undo -y shop-db"); }), "goes back after asking");
        waitFor([&] { return !w.findChild<QDialog *>("updates"); });
    }
    w.look(Window::Startup);
    check(waitFor([&] { return says(w.startup, "started"); }), "explains the start");
    shot("startup");
    w.look(Window::Settings);
    check(waitFor([&] { return says(w.settings, real ? "hello from web" : "node server.js"); }), "shows settings");
    shot("settings");
    if (!real) {
        check(waitFor([&] { return press("Change…"); }) && waitFor([&] { return w.findChild<QDialog *>("run"); }), "opens a container's settings to change them");
        auto *d = w.findChild<QDialog *>("run");
        const auto fields = [&](const char *name) {
            QStringList all;
            for (auto *f : d->findChild<QWidget *>(name)->findChildren<QLineEdit *>()) all << f->text();
            return all.join(' ');
        };
        check(fields("ports") == "3000 3000 127.0.0.1:9229 9229" && fields("env") == "API http://api:8080?a=b", "shows a container's own ports and variables");
        waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
        d->grab().save(out.filePath("change.png"));
        d->findChild<QWidget *>("ports")->findChildren<QLineEdit *>()[0]->setText("3005");
        QStringList asked; // what the warnings said
        const auto save = [&](const QString &button) {
            QTimer::singleShot(300, &w, [&, button] {
                auto *box = qobject_cast<QMessageBox *>(QApplication::activeModalWidget());
                if (!box) return;
                asked << box->text() + '\n' + box->informativeText();
                if (box->parentWidget() != w.findChild<QDialog *>("run")) asked << "not over the dialog";
                for (auto *b : box->findChildren<QPushButton *>()) if (b->text() == button) return b->click();
                box->reject();
            });
            for (auto *b : w.findChild<QDialog *>("run")->findChildren<QPushButton *>()) if (b->text() == "Save") b->click();
            waitFor([t = QDeadlineTimer(400)] { return t.hasExpired(); }); // also when nothing asks
        };
        save("Cancel");
        check(asked.size() == 1 && asked[0].startsWith("Restart shop-web?") && asked[0].contains("stopped and started again"), "warns before it restarts a running container");
        check(service.edited.isNull() && d == w.findChild<QDialog *>("run") && d->isVisible() && fields("ports").startsWith("3005 3000"), "changes nothing after Cancel, and keeps what was typed");
        save("Save and restart");
        check(asked.size() == 2 && waitFor([&] { return !service.edited.isNull(); }), "saves the change");
        const auto want = QJsonDocument::fromJson(R"({"PortBindings":{"3000/tcp":[{"HostIp":"","HostPort":"3005"}],"9229/tcp":[{"HostIp":"127.0.0.1","HostPort":"9229"}]}})");
        check(service.edited == want, "sends only what was changed");
        check(waitFor([&] { return !w.findChild<QDialog *>("run"); }), "closes after saving");
        const auto change = [&](const char *name) {
            w.containers->clearSelection();
            find(w.containers, name)->setSelected(true);
            service.edited = {};
            return waitFor([&] { return press("Change…"); }) && waitFor([&] { return w.findChild<QDialog *>("run"); });
        };
        if (change("web")) save("Cancel");
        check(asked.size() == 2 && service.edited.isNull() && waitFor([&] { return !w.findChild<QDialog *>("run"); }), "does not ask when nothing was changed");
        // The sample service calls every container running when asked for one, so this is also about what the list says now.
        if (change("worker")) w.findChild<QDialog *>("run")->findChild<QWidget *>("ports")->findChildren<QLineEdit *>()[0]->setText("3006"), save("Cancel");
        check(asked.size() == 2 && waitFor([&] { return !service.edited.isNull() && !w.findChild<QDialog *>("run"); }), "changes a stopped container without asking");
        w.containers->clearSelection();
        find(w.containers, "web")->setSelected(true);
    }
#ifndef Q_OS_LINUX
    if (!real) {
        for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "Settings" && !b->isCheckable()) b->click();
        check(waitFor([&] { return w.findChild<QDialog *>("preferences"); }), "opens the settings");
        if (auto *d = w.findChild<QDialog *>("preferences")) {
            waitFor([t = QDeadlineTimer(200)] { return t.hasExpired(); });
            d->grab().save(out.filePath("preferences.png"));
            QJsonObject want{{"memory", "6g"}};
            d->findChild<QLineEdit *>("storage")->setText("/Volumes/Other");
            want["storage"] = "/Volumes/Other";
            d->findChild<QSpinBox *>("memory")->setValue(6);
            confirm("Save and restart");
            for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Save") b->click();
            check(waitFor([&] { return !service.changed.isNull(); }) && service.changed == QJsonDocument(want), "sends only the settings that changed");
            check(waitFor([&] { return !w.findChild<QDialog *>("preferences"); }), "closes the settings after saving");
        }
#ifdef Q_OS_WIN
        // Windows containers: no machine to limit, but the folders can still be chosen.
        service.windows = true;
        service.changed = {};
        w.prefs->click();
        check(w.prefs->isVisible() && waitFor([&] { return w.findChild<QDialog *>("preferences"); }), "has settings for Windows containers too");
        if (auto *d = w.findChild<QDialog *>("preferences")) {
            waitFor([t = QDeadlineTimer(200)] { return t.hasExpired(); });
            d->grab().save(out.filePath("preferences-windows.png"));
            check(!d->findChild<QSpinBox *>("memory") && !d->findChild<QSpinBox *>("cpus"), "without the limits that they do not have");
            d->findChild<QLineEdit *>("temp")->setText("D:/temp");
            confirm("Save and restart");
            for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Save") b->click();
            check(waitFor([&] { return !service.changed.isNull() && !w.findChild<QDialog *>("preferences"); }) && service.changed == QJsonDocument(QJsonObject{{"temp", "D:/temp"}}), "and saves a folder there");
        }
        service.windows = false;
#endif
    }
#endif
    w.look(Window::Log);
    QShortcut *run = nullptr;
    for (auto *s : w.findChildren<QShortcut *>()) if (s->key() == QKeySequence::New) run = s;
    emit run->activated();
    const char *mine = real ? "fromwindow" : "grafana";
    if (!real) {
        waitFor([&] { return w.findChild<QDialog *>("run"); });
        if (auto *d = w.findChild<QDialog *>("run")) d->hide(); // this comes first
        if (auto *shop = find(w.containers, "shop")) clickInRow(w.containers, shop, 1);
        auto *card = w.findChild<QFrame *>("card");
        const auto button = [&](const char *text) { for (auto *b : card->findChildren<QPushButton *>()) if (b->text() == text && b->isVisible()) return b; return static_cast<QPushButton *>(nullptr); };
        check(card && card->isVisible() && button("Turn on"), "opens hot reload from a project's row");
        if (card) {
            auto *every = card->findChild<QDoubleSpinBox *>();
            check(card->findChild<QComboBox *>()->currentText() == "Port 3000", "suggests the page and not the database");
            every->setValue(2.5);
            for (auto *a : card->findChild<QMenu *>()->actions()) if (a->data() != "web") a->trigger();
            button("Turn on")->click();
            check(waitFor([&] { return button("Turn off"); }) && ran.contains("compose -p shop --project-directory /home/me/code/shop watch -d --every 2.5s --no-up --page 3000 web"), "turns it on with the timer, page and services");
            check(says(card, "web is new in 380 ms") && find(w.containers, "shop")->data(0, List::Sub).toString().endsWith("hot reload on"), "shows what it did last");
            shot("reload");
            every->setValue(5);
            check(waitFor([&] { return ran.contains("compose -p shop --project-directory /home/me/code/shop watch -d --every 5.0s --no-up --page 3000 web"); }), "uses another timer at once");
            waitFor([&] { return button("Build now") && button("Build now")->isEnabled(); });
            button("Build now")->click();
            check(ran.contains("compose -p shop --project-directory /home/me/code/shop watch --now"), "builds when asked");
            reload["Error"] = "service web: RUN: The command 'npm run build' returned a non-zero code: 1";
            w.go(Window::Containers);
            w.go(Window::Reload);
            check(waitFor([&] { return says(card, "npm run build") && says(card, "Problem"); }), "shows why a build failed");
            shot("reload-problem");
            waitFor([&] { return button("Turn off") && button("Turn off")->isEnabled(); });
            button("Turn off")->click();
            check(waitFor([&] { return button("Turn on"); }) && !button("Build now"), "turns it off");
        }
        w.go(Window::Containers);
        if (auto *d = w.findChild<QDialog *>("run")) d->show();
    }
    if (auto *d = w.findChild<QDialog *>("run"); d && !real) {
        auto *image = d->findChildren<QLineEdit *>()[0];
        image->setText("redis:8");
        emit image->editingFinished();
        check(waitFor([&] { return d->findChild<QWidget *>("ports")->findChildren<QLineEdit *>()[0]->text() == "8080"; }), "suggests the ports of an image");
        const auto tab = [&](const char *name) { for (auto *b : d->findChildren<QPushButton *>()) if (b->isCheckable() && b->text().startsWith(name)) return b; return static_cast<QPushButton *>(nullptr); };
        const auto field = [&](const char *name) { return d->findChild<QWidget *>(name); };
        check(field("command")->isVisible() && !field("ports")->isVisible() && tab("Network")->text() == "Network (1)" && tab("Environment")->text() == "Environment", "starts with the general tab, and counts what is in the others");
        for (const char *name : {"Network", "Environment", "Volumes"}) {
            tab(name)->click();
            waitFor([t = QDeadlineTimer(50)] { return t.hasExpired(); });
            d->grab().save(out.filePath(QString("run-%1.png").arg(QString(name).toLower())));
        }
        check(!field("command")->isVisible() && !field("ports")->isVisible(), "shows one tab at a time");
        auto *port = field("ports")->findChildren<QLineEdit *>()[0];
        port->setText("nonsense");
        for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Run") b->click();
        check(field("ports")->isVisible() && says(d, "Ports are numbers"), "opens the tab with the mistake");
        for (auto *b : field("ports")->findChildren<QPushButton *>()) if (b->accessibleName() == "Remove") b->click();
        check(tab("Network")->text() == "Network", "counts a removed row no longer");
        tab("General")->click();
        waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
        d->grab().save(out.filePath("run.png"));
        d->findChild<QPushButton *>("help")->click();
        auto *help = d->findChild<QDialog *>("parameters");
        check(help && waitFor([&] { return says(help, "--interactive") && says(help, "cannot do this here yet"); }), "explains all parameters");
        help->findChild<QLineEdit *>()->setText("memory it");
        const auto visible = [&](const char *text) { for (auto *l : help->findChildren<QLabel *>()) if (l->text().contains(text) && l->isVisible()) return true; return false; };
        check(visible("--memory") && visible("Memory and processors") && !visible("--tty") && !visible("General"), "searches in them");
        help->close();
        d->findChild<QLineEdit *>("options")->setText("-it -e SECRET=x --platform linux/arm64");
        d->findChild<QLineEdit *>("command")->setText("sh -c 'echo hi'");
        const auto start = [&] { for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Run") b->click(); };
        start();
        const auto asked = QJsonDocument::fromJson(typed);
        check(ran.last() == "create --print" && asked["Options"] == "-it -e SECRET=x --platform linux/arm64" && asked["Command"] == "sh -c 'echo hi'" && asked["Body"]["Image"] == "redis:8", "hands over the parameters and the command, not on a command line");
        end(false, "cr8: unknown option --nope. Press ? to see all of them.\n");
        check(says(d, "unknown option --nope"), "says what is wrong with a parameter");
        start();
        end(true, R"({"Body":{"Image":"redis:8","Tty":true,"Cmd":["sh"]},"Name":"n","Platform":"linux/arm64","Pull":"missing"})");
        check(waitFor([&] { return QJsonDocument::fromJson(service.sent)["Cmd"][0] == "sh"; }), "creates the container with them");
        d->reject();
        w.containers->clearSelection();
    } else if (d) {
        const auto fields = d->findChildren<QLineEdit *>();
        fields[0]->setText("test:1");
        fields[1]->setText("fromwindow");
        auto ports = d->findChild<QWidget *>("ports")->findChildren<QLineEdit *>();
        ports[0]->setText("18080");
        ports[1]->setText("80");
        waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
        d->grab().save(out.filePath("run.png"));
        for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Run") b->click();
    }
    const auto is = [&](const char *state) { auto *i = find(w.containers, mine); return i && i->text(1) == state; };
    if (real) check(waitFor([&] { return is("Running") && find(w.containers, mine)->text(3) == "18080"; }), "runs an image and publishes its port");
    if (real) check(waitFor([&] { return find(w.containers, mine)->isSelected(); }), "selects the new container");
    if (find(w.containers, mine)) clickInRow(w.containers, find(w.containers, mine), 0);
    check(is("Stopping"), "says at once that a container is stopping");
    check(waitFor([&] { return is("Stopped"); }), "stops a container from its row");
    shot("stopped");
    if (real) confirm("Delete");
    if (real) check(press("Delete") && waitFor([&] { return !find(w.containers, mine); }), "deletes a container after asking");
    if (!real) {
        w.containers->hit(static_cast<Row *>(find(w.containers, "api")->parent()), "map");
        const double before = service.said;
        check(waitFor([&] { return service.said >= before + 8000; }), "asks what flows between containers while the map is open");
        w.containers->clearSelection();
        find(w.containers, "api")->setSelected(true);
        waitFor([t = QDeadlineTimer(300)] { return t.hasExpired(); });
        shot("map");
        for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "All containers") b->click();
        w.containers->clearSelection();
    }
    if (!real) {
        QUrl opened;
        w.openLink = [&](const QUrl &link) { opened = link; };
        w.go(Window::Community);
        auto *form = w.findChild<QStackedWidget *>("letters")->currentWidget();
        auto *send = w.findChild<QPushButton *>("send");
        send->click();
        check(opened.isEmpty(), "does not send an empty form");
        form->findChildren<QLineEdit *>()[0]->setText("It & breaks");
        for (auto *f : form->findChildren<QPlainTextEdit *>()) f->setPlainText("one\ntwo +#");
        shot("community");
        send->click();
        const QUrlQuery q(opened);
        check(q.queryItemValue("template") == "bug.yml" && q.queryItemValue("title", QUrl::FullyDecoded) == "It & breaks" && q.queryItemValue("steps", QUrl::FullyDecoded) == "one\ntwo +#", "without a login, opens GitHub's form filled in");
        for (auto *f : form->findChildren<QPlainTextEdit *>()) f->setPlainText(QString(9000, 'x'));
        send->click();
        check(opened.toEncoded().size() < 7000, "keeps the link short enough for GitHub");
    }
    w.go(Window::Images);
    check(waitFor([&] { return w.images->topLevelItemCount(); }), "lists images");
    shot("images");
    w.go(Window::Volumes);
    check(waitFor([&] { return w.volumes->topLevelItemCount(); }), "lists volumes");
    shot("volumes");
    if (!real) {
        check(waitFor([&] { return find(w.volumes, "shop_pgdata")->data(0, List::Sub).toString().startsWith("2 snapshots, the last 2 hours"); }) && find(w.volumes, "grafana")->data(2, List::Buttons).toStringList().contains("camera|Save a snapshot"), "shows which volumes have snapshots");
        w.volumes->hit(static_cast<Row *>(find(w.volumes, "grafana")), "camera");
        check(waitFor([&] { return service.snapped.contains("POST /_cr8/snapshots"); }), "saves one with one click");
        const auto backups = [&] {
            for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "Backups") b->click();
            waitFor([&] { return w.findChild<QDialog *>("backups"); });
            return w.findChild<QDialog *>("backups");
        };
        if (auto *d = backups(); d) {
            auto *list = static_cast<List *>(d->findChild<QTreeWidget *>());
            check(says(d, "On. The next round") && find(list, "grafana")->data(0, List::Sub) == "Failed: No space left on device" && find(list, "old_backup")->checkState(0) == Qt::Unchecked, "shows how the backups are doing");
            waitFor([t = QDeadlineTimer(200)] { return t.hasExpired(); });
            d->grab().save(out.filePath("backups.png"));
            find(list, "grafana")->setCheckState(0, Qt::Unchecked);
            for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Save") b->click();
            check(waitFor([&] { return !service.saves.isEmpty(); }) && service.saves[0].contains(R"("Skip":["grafana","old_backup"])") && service.saves[0].contains(R"("Folder":"/Volumes/Backup")"), "changes what is saved");
            waitFor([&] { return !w.findChild<QDialog *>("backups"); });
        }
        if (auto *d = backups(); d) {
            auto *list = static_cast<List *>(d->findChild<QTreeWidget *>());
            list->hit(static_cast<Row *>(find(list, "shop_pgdata")), "link Put back");
            waitFor([&] { return d->findChild<QDialog *>("restore"); });
            waitFor([t = QDeadlineTimer(200)] { return t.hasExpired(); });
            auto *r = d->findChild<QDialog *>("restore");
            r->grab().save(out.filePath("restore.png"));
            auto *files = static_cast<List *>(r->findChild<QTreeWidget *>());
            files->hit(static_cast<Row *>(files->topLevelItem(1)), "link Put back");
            check(waitFor([&] { return service.saves.last().startsWith("POST /_cr8/backups/restore"); }), "puts a backup back");
            waitFor([&] { return !w.findChild<QDialog *>("backups"); });
        }
        clickInRow(w.volumes, find(w.volumes, "shop_pgdata"), 0);
        check(waitFor([&] { return w.files->isVisible() && w.files->topLevelItemCount() == 7; }) && says(&w, "7 items"), "shows the files in a volume");
        check(w.files->topLevelItem(0)->text(0) == "base & more" && w.files->topLevelItem(1)->text(0) == "pg_wal" && w.files->topLevelItem(2)->text(0) != "pg_wal", "folders first");
        w.files->sortByColumn(2, Qt::DescendingOrder);
        check(w.files->topLevelItem(1)->data(0, List::Glyph) == "folder" && w.files->topLevelItem(2)->text(0) == "dump.bin", "also when sorted by size");
        w.files->sortByColumn(0, Qt::AscendingOrder);
        shot("files");
        w.files->setCurrentItem(find(w.files, "postgresql.conf"));
        check(waitFor([&] { return w.preview->isVisible() && w.preview->toPlainText().contains("max_connections"); }), "shows what is in a file");
        shot("files-preview");
        QString asked;
        w.pickFile = [&](const QString &, const QString &name, const QString &) { return asked = name, out.filePath("copied.conf"); };
        w.files->hit(static_cast<Row *>(find(w.files, "postgresql.conf")), "save");
        const auto copied = [&] { QFile f(out.filePath("copied.conf")); return f.open(QIODevice::ReadOnly) ? f.readAll() : QByteArray(); };
        check(waitFor([&] { return copied().startsWith("# postgresql.conf\nmax"); }) && asked == "postgresql.conf", "saves a copy of it");
        w.files->setCurrentItem(find(w.files, "dump.bin"));
        check(waitFor([&] { return w.preview->toPlainText().contains("not a text file"); }), "does not show binary files as text");
        w.files->hit(static_cast<Row *>(find(w.files, "base & more")), "right");
        check(waitFor([&] { return says(&w, "This folder is empty"); }) && says(&w, "/base & more") && !w.preview->isVisible(), "opens a folder in it");
        for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "Up" && b->isVisible()) b->click();
        check(waitFor([&] { return find(w.files, "pg_wal"); }), "goes up again");
        w.files->hit(static_cast<Row *>(find(w.files, "pg_wal")), "right");
        check(waitFor([&] { return says(&w, "No such file or directory"); }), "says why a folder cannot be shown");
        w.go(Window::Volumes);
        check(w.volumes->isVisible() && !w.files->isVisible(), "goes back to the volumes");
        w.volumes->hit(static_cast<Row *>(find(w.volumes, "shop_pgdata")), "back");
        auto *d = w.findChild<QDialog *>("snapshots");
        auto *all = static_cast<List *>(d->findChild<QTreeWidget *>());
        d->grab().save(out.filePath("snapshots.png"));
        all->hit(static_cast<Row *>(all->topLevelItem(0)), "link Go back");
        check(waitFor([&] { return service.snapped.last().startsWith("POST /_cr8/snapshots/shop_pgdata/20261229"); }) && service.snapped.last().endsWith("/restore"), "goes back to the newest, which is at the top");
    }
    w.go(Window::Networks);
    check(waitFor([&] { return w.networks->topLevelItemCount(); }), "lists networks");
    shot("networks");
    if (!real) {
        const auto button = [&](QWidget *in, const QString &text) { for (auto *b : in->findChildren<QPushButton *>()) if (b->text() == text && b->isVisible()) return b; return static_cast<QPushButton *>(nullptr); };
        const auto tab = [&](const QString &name) { for (auto *b : w.findChildren<QPushButton *>()) if (b->isCheckable() && b->isVisible() && b->text().startsWith(name) && b->text() != "Networks") b->click(); };
        auto *shop = find(w.networks, "shop_default");
        check(shop && shop->childCount() == 4 && shop->text(1) == "10.210.1.0/24" && !find(w.networks, "none") && find(w.networks, "vault")->text(2) == "Only itself", "shows what is in them and what they reach");
        check(find(w.networks, "shop-db")->data(0, List::Sub) == "also called db" && find(w.networks, "shop-db")->text(1) == "10.210.1.4" && find(w.networks, "shop-worker")->text(1) == "Not running", "shows names and addresses");
        confirm("Delete");
        button(&w, "Delete unused")->click();
        check(waitFor([&] { return service.asked.size() == 2; }) && service.asked.join(' ').contains("/networks/old_default") && service.asked.join(' ').contains("/networks/vault"), "deletes only networks that nothing uses");
        service.asked.clear();
        confirm("Cancel");
        w.networks->hit(static_cast<Row *>(find(w.networks, "shop_default")), "trash");
        check(service.asked.isEmpty(), "keeps a network after Cancel");
        confirm("Disconnect and delete");
        w.networks->hit(static_cast<Row *>(find(w.networks, "shop_default")), "trash");
        check(waitFor([&] { return service.asked.size() == 5; }) && service.asked[0].contains("/disconnect") && service.asked[4].startsWith("DELETE"), "disconnects containers before it deletes their network");
        service.asked.clear();

        button(&w, "New network")->click();
        auto *d = w.findChild<QDialog *>("network");
        check(d && d->findChild<QLineEdit *>("range")->placeholderText().contains("10.210.4.0/24"), "suggests addresses that are free");
        d->findChild<QLineEdit *>("name")->setText("mine");
        d->findChild<QLineEdit *>("range")->setText("10.210.3.128/25");
        button(d, "Create")->click();
        check(says(d, "The network vault already uses 10.210.3.0/24") && service.asked.isEmpty(), "says who has the addresses already");
        d->findChild<QLineEdit *>("range")->setText("10.50.0.0/24");
        for (auto *t : d->findChildren<QCheckBox *>()) if (t->text() == "cache") t->click();
        waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
        d->grab().save(out.filePath("network-new.png"));
        button(d, "Create")->click();
        check(waitFor([&] { return service.asked.size() == 2; }) && service.asked[0].contains(R"("Subnet":"10.50.0.0/24")") && service.asked[1].startsWith("POST /networks/mine/connect"), "creates one with containers in it");
        service.asked.clear();

        w.networks->hit(static_cast<Row *>(find(w.networks, "vault")), "plus");
        d = w.findChild<QDialog *>("connect-network");
        check(d && !button(d, "Connect")->isEnabled(), "needs a container to connect");
        for (auto *t : d->findChildren<QCheckBox *>()) if (t->text() == "shop-db") t->click();
        d->findChild<QLineEdit *>("aliases")->setText("store, sql");
        d->findChild<QLineEdit *>("address")->setText("10.9.9.9");
        button(d, "Connect")->click();
        check(says(d, "is not an address in this network"), "refuses an address from elsewhere");
        d->findChild<QLineEdit *>("address")->setText("10.210.3.9");
        waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
        d->grab().save(out.filePath("network-connect.png"));
        button(d, "Connect")->click();
        check(waitFor([&] { return service.asked.size() == 1; }) && service.asked[0].contains(R"("Aliases":["store","sql"])") && service.asked[0].contains(R"("IPv4Address":"10.210.3.9")"), "connects with other names and a fixed address");
        service.asked.clear();

        const auto portOf = [&](const char *container) { return static_cast<Row *>(w.ports->findItems(container, Qt::MatchExactly, 2).value(0)); };
        tab("Published ports");
        check(waitFor([&] { auto *p = find(w.ports, "3000"); return p && portOf("shop-web")->text(3) == "This computer" && find(w.ports, "5432")->text(3) == "Every computer"; }), "says who can reach a port");
        check(waitFor([&] { for (auto *i : w.ports->findItems("shop-worker", Qt::MatchExactly, 2)) if (i->text(3) == "Taken by shop-web") return true; return false; }), "says which container has the port a stopped one wants");
        w.findChild<QLineEdit *>("port")->setText("5432");
        button(&w, "What uses it?")->click();
        check(waitFor([&] { return says(&w, "Port 5432 is used by postgres."); }), "finds out what uses a port");
        service.edited = {};
        confirm("Only this computer");
        w.ports->hit(portOf("shop-web"), "lock");
        check(waitFor([&] { return !service.edited.isNull(); }) && service.edited == QJsonDocument::fromJson(R"({"PortBindings":{"3000/tcp":[{"HostIp":"127.0.0.1","HostPort":"3000"}],"9229/tcp":[{"HostIp":"127.0.0.1","HostPort":"9229"}]}})"), "closes a port to others, and leaves the rest");
        shot("ports");

        tab("Names");
        shot("names-off");
        confirm("Use port 8000");
        button(&w, "Turn on names")->click();
        check(waitFor([&] { return w.names->isVisible() && w.names->topLevelItemCount() == 3; }) && service.named.endsWith("on=1&port=8000"), "turns names on, at another port if 80 is taken");
        QUrl opened;
        const auto before = std::exchange(w.openLink, [&](const QUrl &u) { opened = u; });
        w.names->hit(static_cast<Row *>(w.names->findItems("shop-web", Qt::MatchExactly, 1).value(0)), "globe");
        w.openLink = before;
        check(opened == QUrl("http://web.shop.localhost:8000") && w.names->findItems("worker", Qt::MatchExactly, 1).value(0)->text(2) == "Unknown", "opens a container by name, and says when the port is unknown");
        shot("names");

        tab("Check");
        check(waitFor([&] { return says(&w, "10.210.1.0/24 is also at utun4"); }) && says(&w, "looks like PostgreSQL"), "finds a VPN with the same addresses, and a database that is open to others");
        button(&w, "Change addresses")->click();
        d = w.findChild<QDialog *>("move-network");
        check(d && d->findChild<QLineEdit *>("range")->text() == "10.210.4.0/24" && says(d, "shop-api, shop-db, shop-web"), "says what restarts when addresses change");
        waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
        d->grab().save(out.filePath("network-move.png"));
        button(d, "Change")->click();
        check(waitFor([&] { return service.asked.size() == 1; }) && service.asked[0].startsWith("POST /_cr8/networks/move") && waitFor([&] { return !w.findChild<QDialog *>("move-network"); }), "gives a network other addresses");
        service.asked.clear();

        auto *from = w.findChild<QComboBox *>("testFrom"), *to = w.findChild<QComboBox *>("testTo"), *port = w.findChild<QComboBox *>("testPort");
        auto *go = w.findChild<QPushButton *>("test");
        const auto test = [&](const char *a, const char *b) { from->setCurrentText(a), to->setCurrentText(b), go->click(); };
        test("shop-web", "cache");
        check(waitFor([&] { return says(&w, "shop-web and cache have no network in common"); }), "says that two containers share no network");
        inside = "   0: 0100007F:1538 00000000:0000 0A 0\n";
        test("shop-web", "shop-db");
        check(port->currentText() == "5432" && waitFor([&] { return says(&w, "only listens on 127.0.0.1"); }), "says that a program listens only for itself");
        inside = "   0: 00000000:0050 00000000:0000 0A 0\n";
        go->click();
        check(waitFor([&] { return says(&w, "Nothing in shop-db listens on port 5432. It listens on 80."); }), "says on which port a program listens instead");
        inside = "   0: 00000000:1538 00000000:0000 0A 0\n", tried = "open\n";
        go->click();
        check(waitFor([&] { return says(&w, "It works: shop-web reaches db:5432"); }) && ran.last().endsWith("sh db 5432"), "tries a connection by the name to use");
        shot("network-check");
        tried = "nameless\n";
        test("shop-web", "The internet");
        check(port->currentText() == "443" && waitFor([&] { return says(&w, "Its DNS server does not answer"); }), "explains when names do not work");
    }
#ifdef Q_OS_WIN
    w.go(Window::Devices);
    check(!w.devices->isVisible(), "does not open devices, which are not possible on Windows yet");
#else
    if (!real) {
        w.go(Window::Devices);
        check(waitFor([&] { return w.devices->topLevelItemCount() == 3; }) && find(w.devices, "zigbee")->text(1) == "grafana, worker" && find(w.devices, "photos")->data(0, List::Sub).toString().contains("unplugged"), "lists devices and who shares them");
        shot("devices");
        const auto dialog = [&](const char *row, const char *what) {
            w.devices->hit(static_cast<Row *>(find(w.devices, row)), what);
            return w.findChild<QDialog *>("device");
        };
        const auto press = [&](QDialog *d, const char *name) { for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == name) b->click(); };
        if (auto *d = dialog("zigbee", "network"); d) {
            auto *list = static_cast<List *>(d->findChild<QTreeWidget *>());
            waitFor([t = QDeadlineTimer(200)] { return t.hasExpired(); });
            d->grab().save(out.filePath("device.png"));
            find(list, "worker")->setCheckState(0, Qt::Unchecked);
            find(list, "shop-web")->setCheckState(0, Qt::Checked);
            press(d, "Save");
            check(waitFor([&] { return service.plugged.size() == 2; }) && service.plugged.contains("POST /_cr8/devices/zigbee/connect?container=shop-web") && service.plugged.contains("POST /_cr8/devices/zigbee/disconnect?container=worker"), "changes which containers have a device");
            waitFor([&] { return !w.findChild<QDialog *>("device"); });
        }
        service.plugged.clear();
        if (auto *d = dialog("Arduino Uno", "link Share"); d) {
            auto *list = static_cast<List *>(d->findChild<QTreeWidget *>());
            for (const char *c : {"grafana", "shop-db"}) find(list, c)->setCheckState(0, Qt::Checked);
            press(d, "Share");
            check(waitFor([&] { return service.plugged.size() == 3; }) && service.plugged[0].startsWith("POST /_cr8/devices?id=usb%3A2341") && service.plugged.contains("POST /_cr8/devices/arduino-uno/connect?container=shop-db"), "takes a device in and gives it to two containers at once");
        }
    }
#endif
    w.go(Window::Clean);
    check(waitFor([&] { return w.junk->topLevelItemCount(); }), "lists what can be deleted");
    bool ticked = false;
    for (int i = 0; i < w.junk->topLevelItemCount(); i++) ticked |= QStringList{"Volume", "Container"}.contains(w.junk->topLevelItem(i)->text(1)) && w.junk->topLevelItem(i)->checkState(0) == Qt::Checked;
    check(!ticked, "never ticks volumes or containers by itself");
    if (!real) {
        for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "a month") b->click();
        QStringList picked;
        for (int i = 0; i < w.junk->topLevelItemCount(); i++) if (w.junk->topLevelItem(i)->checkState(0) == Qt::Checked) picked << w.junk->topLevelItem(i)->text(0);
        check(picked == QStringList{"untagged image"}, "ticks by age");
    }
    shot("clean");
    if (!real) {
        const auto press = [&](const char *name) { for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == name) return b->click(); };
        const auto tickedRows = [&] {
            int n = 0;
            for (int i = 0; i < w.junk->topLevelItemCount(); i++) n += w.junk->topLevelItem(i)->checkState(0) == Qt::Checked;
            return n;
        };
        press("Select all");
        const int all = tickedRows();
        shot("clean-all");
        press("Select none");
        check(all == w.junk->topLevelItemCount() && !tickedRows(), "selects everything, and nothing again");
    }
    if (!real) {
        w.go(Window::GitHub);
        auto *link = w.findChild<QPushButton *>("connect");
        check(waitFor([&] { return link->isVisible() && link->text() == "Connect GitHub"; }), "invites to connect GitHub");
        shot("github-connect");
        link->click();
        hear(R"({"code":"ABCD-1234","page":"https://github.com/login/device"})");
        check(ran.last() == "github login --format json --browser" && says(&w, "ABCD-1234") && link->text() == "Copy the code and open GitHub", "shows the code to type on GitHub");
        shot("github-code");
        github["user"] = "me";
        end(true, "{}");
        const auto row = [&](const char *name) { return find(w.repos, name); };
        check(waitFor([&] { return w.gitWait->isVisible() && w.gitWait->moves(); }) && says(&w, "Getting your repositories") && !says(&w, "0 repositories"), "shows that the repositories are on their way");
        waitFor([t = QDeadlineTimer(150)] { return t.hasExpired(); });
        w.grab().save(out.filePath("github-loading.png")); // at once, before the list is there
        check(waitFor([&] { return row("me/site"); }) && !w.gitWait->moves(), "and stops moving when they are there");
        check(row("me/site") && row("me/shop")->data(2, List::Links).toStringList() == QStringList{"Build and run"} && row("team/notes")->data(2, List::Links).toStringList().isEmpty(), "lists the repositories, and which can run");
        check(row("me/blog")->data(2, List::Links).toStringList() == QStringList{"Build and run"} && row("me/blog")->data(1, List::Sub) == "Cr8 sees Node.js in server" && row("me/notepad")->data(2, List::Links).toStringList().isEmpty() && row("me/notepad")->data(1, List::Sub) == "Is a desktop program (Electron)", "says what one without a Dockerfile is");
        waitFor([t = QDeadlineTimer(5000)] { return t.hasExpired(); }); // the message goes away
        shot("github");
        // The button with words, at the left of its column.
        const auto press = [&](const char *name) {
            const auto line = w.repos->visualItemRect(row(name));
            const QPointF at(w.repos->header()->sectionViewportPosition(2) + 20, line.center().y());
            for (auto type : {QEvent::MouseButtonPress, QEvent::MouseButtonRelease}) {
                QMouseEvent e(type, at, w.repos->viewport()->mapToGlobal(at), Qt::LeftButton, type == QEvent::MouseButtonPress ? Qt::LeftButton : Qt::NoButton, Qt::NoModifier);
                QApplication::sendEvent(w.repos->viewport(), &e);
            }
        };
        press("me/shop");
        check(waitFor([&] { return ran.last() == "github run me/shop"; }) && ran.contains("github folder /home/me/code"), "one click asks for the folder once, and clones, builds and runs");
        hear("web | Step 3/6 : RUN npm ci");
        check(row("me/shop")->text(1) == "Working" && row("me/shop")->data(1, List::Sub).toString().contains("npm ci"), "shows how far it is");
        shot("github-working");
        end(false, "web | Step 3/6 : RUN npm ci\ncr8: service web: the command 'npm ci' returned a non-zero code: 1\n");
        check(waitFor([&] { return row("me/shop")->text(1) == "Failed"; }) && row("me/shop")->data(1, List::Sub).toString().contains("returned a non-zero code") && row("me/shop")->data(2, List::Links).toStringList() == QStringList{"Try again"}, "says why a build failed");
        shot("github-failed");
        github["places"] = QJsonObject{{"me/shop", "/home/me/code/shop"}, {"me/blog", "/home/me/code/blog"}};
        waitFor([t = QDeadlineTimer(300)] { return t.hasExpired(); });
        press("me/shop");
        end(true, "me/shop runs: http://localhost:3000\n");
        check(waitFor([&] { return row("me/shop")->text(1) == "Running"; }) && row("me/shop")->data(2, List::Links).toStringList() == QStringList{"3000", "5432", "8080"}, "links to what runs");
        shot("github-running");
        w.repos->hit(static_cast<Row *>(row("me/blog")), "file");
        check(waitFor([&] { return w.findChild<QDialog *>("text"); }) && ran.last() == "init --print /home/me/code/blog" && w.findChild<QDialog *>("text")->findChild<QPlainTextEdit *>()->toPlainText().contains("FROM node:22"), "shows what Cr8 wrote to build it");
        w.findChild<QDialog *>("text")->grab().save(out.filePath("github-written.png"));
        for (auto *b : w.findChild<QDialog *>("text")->findChildren<QPushButton *>()) b->click();
        check(waitFor([&] { return ran.contains("init --yes /home/me/code/blog"); }), "and puts it into the project");
        for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "Disconnect") b->click();
        check(waitFor([&] { return link->isVisible(); }), "disconnects");
        for (auto *b : w.findChildren<QPushButton *>()) if (b->text() == "Use an access token") b->click();
        auto *d = w.findChild<QDialog *>("token");
        check(d && d->findChild<QLineEdit *>()->echoMode() == QLineEdit::Password, "takes a token instead, and hides it");
        if (d) {
            d->findChild<QLineEdit *>()->setText("secret");
            waitFor([t = QDeadlineTimer(100)] { return t.hasExpired(); });
            d->grab().save(out.filePath("github-token.png"));
            for (auto *b : d->findChildren<QPushButton *>()) if (b->text() == "Connect") b->click();
            check(ran.last() == "github login --format json --token-stdin" && typed == "secret", "never puts the token on a command line");
        }
    }
    return failures;
}
