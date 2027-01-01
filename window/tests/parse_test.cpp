// Checks the functions that turn text into data. No window is needed.
#include "../parse.h"
#include <QtTest>

class ParseTest : public QObject {
    Q_OBJECT
private slots:
    void containers() {
        const auto state = [](const char *s, const char *status) { return stateOf({{"State", s}, {"Status", status}}); };
        QVERIFY(state("running", "Up 2 s (health: starting)") == "Starting" && state("running", "Up 2 s") == "Running" && state("running", "Up 1 s (unhealthy)") == "Unhealthy");
        QVERIFY(state("exited", "Exited (143) 1 s ago") == "Stopped" && state("exited", "Exited (1) 1 s ago") == "Failed, exit code 1");
        QVERIFY(sinceOf({{"Status", "Up 2 hours (healthy)"}}) == "2 hours" && sinceOf({{"Status", "Exited (0) 3 days ago"}}) == "3 days ago" && sinceOf({{"Status", "Created"}}).isEmpty());
    }

    void ports() {
        const auto p = parsePort("0.0.0.0:53:54/udp");
        QVERIFY(p && p->ip == "0.0.0.0" && p->host == "53" && p->inside == "54/udp" && parsePort("1:2")->ip == "127.0.0.1" && !parsePort("80") && !parsePort("a:b") && parsePort("[::1]:80:80")->ip == "::1");
    }

    void addressRanges() {
        const auto range = [](const char *s) { return *parseRange(s); };
        QVERIFY(range("10.5.3.9/16").text() == "10.5.0.0/16" && range("10.0.0.0/8").overlaps(range("10.210.0.0/24")) && !range("10.210.0.0/24").overlaps(range("10.210.1.0/24")) && !parseRange("10.0.0.0") && !parseRange("10.0.0/24") && !parseRange("10.0.0.0/33") && !parseRange("300.0.0.0/8"));
        QVERIFY(freeRange({range("10.210.0.0/23")}) == "10.210.2.0/24" && freeRange({range("10.0.0.0/8")}) == "172.31.0.0/24" && freeRange({range("0.0.0.0/0")}).isEmpty());
    }

    void routes() {
        const auto ways = [](const char *text) { QStringList out; for (const auto &r : routesIn(text)) out << r.text() + ' ' + r.from; return out.join(", "); };
        QVERIFY(ways("Routing tables\n\nInternet:\nDestination        Gateway            Flags               Netif Expire\n0/1                10.8.0.1           UGScg               utun4\ndefault            192.168.1.254      UGScg                 en0\n10/8               utun4              USc                 utun4\n127                127.0.0.1          UCS                   lo0\n127.0.0.1          127.0.0.1          UH                    lo0\n128.0/1            10.8.0.1           UGSc                utun4\n169.254            link#11            UCS                   en0      !\n192.168.1          link#11            UCS                   en0      !\n5.6.7.8            192.168.1.254      UGHS                  en0\n224.0.0/4          link#11            UmCS                  en0      !\n") == "10.0.0.0/8 utun4, 192.168.1.0/24 en0, 5.6.7.8/32 en0");
        QVERIFY(ways("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\nwlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\ntun0\t0000080A\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\ncr8-0123456789a\t0000D20A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n") == "10.8.0.0/16 tun0");
        QVERIFY(ways("Active Routes:\r\nNetwork Destination        Netmask          Gateway       Interface  Metric\r\n          0.0.0.0          0.0.0.0      192.168.1.1     192.168.1.20     25\r\n       172.31.0.0      255.255.0.0         On-link       172.31.0.9    281\r\n") == "172.31.0.0/16 172.31.0.9");
    }

    void listeners() {
        QVERIFY((listenersIn("  sl  local_address rem_address   st\n   0: 0100007F:0BB8 00000000:0000 0A 0\n   1: 00000000:1F90 00000000:0000 0A 0\n   2: 0B00007F:9C40 00000000:0000 0A 0\n   3: 0200D20A:0050 0300D20A:9C41 01 0\n   0: 00000000000000000000000001000000:1538 00000000000000000000000000000000:0000 0A 0\n   1: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 0\n   2: 0000000000000000FFFF00000100007F:0051 00000000000000000000000000000000:0000 0A 0\n") == QMap<int, bool>{{3000, false}, {8080, true}, {5432, false}, {80, true}, {81, false}}));
    }

    void logs() {
        LogMerge merge;
        merge.add("a", "2026-01-01T00:00:01Z one\n2026-01-01T00:00:03Z thr");
        merge.add("b", "2026-01-01T00:00:02Z two\n");
        merge.add("a", "ee\n");
        const auto told = [&] { QString all; for (const auto &l : merge.take()) all += l.from + ':' + l.text + ' '; return all; };
        QVERIFY(told() == "a:one b:two a:three ");
        merge.again("a");
        merge.add("a", "2026-01-01T00:00:03Z three\n2026-01-01T00:00:04Z four\n");
        QVERIFY(told() == "a:four ");
        LogReader log(false);
        const QByteArray raw("\x01\0\0\0\0\0\0\x03h\xc3\xa9\x02\0\0\0\0\0\0\x07\x1b[1mok\n", 26);
        QString text;
        for (char c : raw) text += log.read(QByteArray(1, c));
        QVERIFY(text == QString::fromUtf8("h\xc3\xa9") + "ok\n" || text == QString::fromUtf8("h\xc3\xa9\x1b[1mok\n"));
        QVERIFY(LogReader(true).read("\x1b[31mred\x1b[0m\r\n") == "red\n");
    }
};

QTEST_APPLESS_MAIN(ParseTest)
#include "parse_test.moc"
