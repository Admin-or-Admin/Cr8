// Checks the window with a real engine: the service at CR8_SOCKET, which must have a running container called seen and the image test:1.
#include "fake_service.h"

class RealTest : public QObject {
    Q_OBJECT
    QTemporaryDir scratch;

private slots:
    void initTestCase() {
        QApplication::setOrganizationName("Cr8-test");
        QSettings::setPath(QSettings::NativeFormat, QSettings::UserScope, scratch.path());
    }

    void containers() {
        Window w;
        w.show();
        QTRY_VERIFY_WITH_TIMEOUT(find(w.containers, "seen"), 10000);
        find(w.containers, "seen")->setSelected(true);
        QTRY_VERIFY(w.log->toPlainText().contains("hello from here"));
        QTRY_VERIFY(find(w.containers, "seen")->text(5).endsWith("B")); // memory

        // Runs an image, stops the container and deletes it.
        for (auto *s : w.findChildren<QShortcut *>()) if (s->key() == QKeySequence::New) emit s->activated();
        QTRY_VERIFY(w.findChild<QDialog *>("run"));
        auto *d = w.findChild<QDialog *>("run");
        d->findChildren<QLineEdit *>()[0]->setText("test:1");
        d->findChildren<QLineEdit *>()[1]->setText("fromwindow");
        const auto ports = d->findChild<QWidget *>("ports")->findChildren<QLineEdit *>();
        ports[0]->setText("18080");
        ports[1]->setText("80");
        button(d, "Run")->click();
        const auto is = [&](const char *state) { auto *i = find(w.containers, "fromwindow"); return i && i->text(1) == state; };
        QTRY_VERIFY_WITH_TIMEOUT(is("Running") && find(w.containers, "fromwindow")->text(3) == "18080", 10000);
        QTRY_VERIFY(find(w.containers, "fromwindow")->isSelected());
        clickInRow(w.containers, find(w.containers, "fromwindow"), 0);
        QTRY_VERIFY_WITH_TIMEOUT(is("Stopped"), 15000);
        confirm("Delete");
        for (auto *a : w.findChildren<QAction *>()) if (a->text() == "Delete" && a->isEnabled()) { a->trigger(); break; }
        QTRY_VERIFY_WITH_TIMEOUT(!find(w.containers, "fromwindow"), 10000);
    }

    void images() {
        Window w;
        w.show();
        w.go(Window::Images);
        QTRY_VERIFY_WITH_TIMEOUT(w.images->topLevelItemCount(), 10000);
    }
};

QTEST_MAIN(RealTest)
#include "real_test.moc"
