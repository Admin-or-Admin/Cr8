// For the tests: a service with sample data, and small helpers.
#pragma once
#include "../window.h"
#include <QtTest>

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
        static int number = 0;
        listen(QString("cr8-window-test-%1-%2").arg(QCoreApplication::applicationPid()).arg(++number));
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

inline bool says(QWidget *in, const char *text) {
    for (auto *l : in->findChildren<QLabel *>()) if (l->text().contains(text)) return true;
    return false;
}

inline QTreeWidgetItem *find(QTreeWidget *t, const char *name) { return t->findItems(name, Qt::MatchExactly | Qt::MatchRecursive).value(0); }

inline QPushButton *button(QWidget *in, const QString &text) {
    for (auto *b : in->findChildren<QPushButton *>()) if (b->text() == text && b->isVisible()) return b;
    return nullptr;
}

// Clicks a button inside a row, counted from the right.
inline void clickInRow(List *list, QTreeWidgetItem *i, int fromRight) {
    const QPointF at(list->viewport()->width() - 32 - 32 * fromRight, list->visualItemRect(i).center().y());
    for (auto type : {QEvent::MouseButtonPress, QEvent::MouseButtonRelease}) {
        QMouseEvent e(type, at, list->viewport()->mapToGlobal(at), Qt::LeftButton, type == QEvent::MouseButtonPress ? Qt::LeftButton : Qt::NoButton, Qt::NoModifier);
        QApplication::sendEvent(list->viewport(), &e);
    }
}

// Presses a button of the next question that comes up.
inline void confirm(const QString &text) {
    QTimer::singleShot(100, qApp, [=] {
        if (auto *box = QApplication::activeModalWidget()) if (auto *b = button(box, text)) b->click();
    });
}
