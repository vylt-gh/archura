/* SPDX-FileCopyrightText: 2026 Archura Contributors
 * SPDX-License-Identifier: LGPL-2.0-or-later
 */

#include "DomCaptureManager.h"
#include "ExportManager.h"
#include "Gui/InlineMessageModel.h"
#include "Gui/SelectionEditor.h"
#include "ImageMetaData.h"
#include "SpectacleCore.h"
#include "settings.h"

#include <KLocalizedString>
#include <KSystemClipboard>

#include <QClipboard>
#include <QCoreApplication>
#include <QDesktopServices>
#include <QDir>
#include <QFile>
#include <QFileDialog>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMimeData>
#include <QStandardPaths>
#include <QUrl>

using namespace Qt::StringLiterals;

static DomCaptureManager *s_domInstance = nullptr;

DomCaptureManager::DomCaptureManager(QObject *parent)
    : QObject(parent)
    , m_tempDir(std::make_unique<QTemporaryDir>())
{
}

DomCaptureManager::~DomCaptureManager()
{
    if (m_captureProc && m_captureProc->state() != QProcess::NotRunning) {
        m_captureProc->kill();
        m_captureProc->waitForFinished(500);
    }
    if (m_upscaleProc && m_upscaleProc->state() != QProcess::NotRunning) {
        m_upscaleProc->kill();
        m_upscaleProc->waitForFinished(500);
    }
    if (m_exportProc && m_exportProc->state() != QProcess::NotRunning) {
        m_exportProc->kill();
        m_exportProc->waitForFinished(500);
    }
    if (s_domInstance == this) {
        s_domInstance = nullptr;
    }
}

DomCaptureManager *DomCaptureManager::instance()
{
    if (!s_domInstance) {
        s_domInstance = new DomCaptureManager(QCoreApplication::instance());
    }
    return s_domInstance;
}

QString DomCaptureManager::archuraBinaryPath() const
{
#ifdef ARCHURA_CLI_PATH
    const QString compiled = QStringLiteral(ARCHURA_CLI_PATH);
    if (QFileInfo::exists(compiled)) {
        return compiled;
    }
#endif
    const QString releasePath = QCoreApplication::applicationDirPath() + u"/../../../target/release/archura"_s;
    if (QFileInfo::exists(releasePath)) {
        return QFileInfo(releasePath).canonicalFilePath();
    }
    const QString debugPath = QCoreApplication::applicationDirPath() + u"/../../../target/debug/archura"_s;
    if (QFileInfo::exists(debugPath)) {
        return QFileInfo(debugPath).canonicalFilePath();
    }
    return QStandardPaths::findExecutable(u"archura"_s);
}

void DomCaptureManager::captureForImage(const QImage &image, const QString &windowTitle, bool isFullScreen)
{
    if (isFullScreen || image.isNull() || !m_tempDir || !m_tempDir->isValid()) {
        m_hasDom = false;
        m_busy = false;
        m_currentArchivePath.clear();
        Q_EMIT domStateChanged();
        return;
    }

    ++m_generation;
    const QString pixelsPath = m_tempDir->filePath(u"px-%1.png"_s.arg(m_generation));
    const QString archivePath = m_tempDir->filePath(u"cap-%1.archura"_s.arg(m_generation));
    if (!image.save(pixelsPath, "PNG")) {
        return;
    }

    QStringList args;
    args << u"capture"_s << u"--json"_s << u"--pixels"_s << pixelsPath << u"-o"_s << archivePath;
    if (!windowTitle.trimmed().isEmpty()) {
        args << u"--mode"_s << u"window"_s << u"--window"_s << windowTitle.trimmed();
    } else {
        args << u"--mode"_s << u"active"_s;
    }

    startCaptureProcess(args, archivePath, pixelsPath);
}

void DomCaptureManager::captureForRegion(const QRectF &screenRect, const QImage &croppedImage)
{
    if (screenRect.width() < 2.0 || screenRect.height() < 2.0 || croppedImage.isNull() || !m_tempDir || !m_tempDir->isValid()) {
        m_hasDom = false;
        m_busy = false;
        m_currentArchivePath.clear();
        Q_EMIT domStateChanged();
        return;
    }

    ++m_generation;
    const QString pixelsPath = m_tempDir->filePath(u"px-%1.png"_s.arg(m_generation));
    const QString archivePath = m_tempDir->filePath(u"cap-%1.archura"_s.arg(m_generation));
    if (!croppedImage.save(pixelsPath, "PNG")) {
        return;
    }

    const QString rectArg = u"%1,%2,%3,%4"_s
                                .arg(qRound(screenRect.x()))
                                .arg(qRound(screenRect.y()))
                                .arg(qRound(screenRect.width()))
                                .arg(qRound(screenRect.height()));

    QStringList args;
    args << u"capture"_s << u"--mode"_s << u"region"_s << u"--rect"_s << rectArg << u"--pixels"_s << pixelsPath << u"--json"_s << u"-o"_s << archivePath;

    startCaptureProcess(args, archivePath, pixelsPath);
}

void DomCaptureManager::startCaptureProcess(const QStringList &args, const QString &archivePath, const QString &pixelsPath)
{
    const QString bin = archuraBinaryPath();
    if (bin.isEmpty()) {
        m_hasDom = false;
        m_busy = false;
        Q_EMIT domStateChanged();
        return;
    }

    if (m_captureProc) {
        m_captureProc->disconnect(this);
        if (m_captureProc->state() != QProcess::NotRunning) {
            m_captureProc->kill();
        }
        m_captureProc->deleteLater();
        m_captureProc = nullptr;
    }

    m_hasDom = false;
    m_busy = true;
    m_currentArchivePath.clear();
    Q_EMIT domStateChanged();

    const quint64 gen = m_generation;
    auto *proc = new QProcess(this);
    m_captureProc = proc;

    connect(proc, QOverload<int, QProcess::ExitStatus>::of(&QProcess::finished), this,
            [this, proc, gen, archivePath, pixelsPath](int exitCode, QProcess::ExitStatus status) {
                QFile::remove(pixelsPath);
                if (m_captureProc == proc) {
                    m_captureProc = nullptr;
                }
                const QByteArray stdoutBytes = proc->readAllStandardOutput();
                proc->deleteLater();

                if (gen != m_generation) {
                    QFile::remove(archivePath);
                    return;
                }

                m_busy = false;
                if (status == QProcess::NormalExit && exitCode == 0 && QFileInfo::exists(archivePath)) {
                    const QJsonDocument doc = QJsonDocument::fromJson(stdoutBytes.trimmed());
                    const QJsonObject obj = doc.object();
                    m_hasDom = obj.value(u"has_dom"_s).toBool(false);
                    m_currentArchivePath = m_hasDom ? archivePath : QString();
                } else {
                    m_hasDom = false;
                    m_currentArchivePath.clear();
                }
                Q_EMIT domStateChanged();

                auto callbacks = std::move(m_readyCallbacks);
                m_readyCallbacks.clear();
                for (auto &cb : callbacks) {
                    if (cb) {
                        cb();
                    }
                }
            });

    proc->start(bin, args);
}

void DomCaptureManager::whenReady(std::function<void()> callback)
{
    if (!m_busy) {
        if (callback) {
            callback();
        }
        return;
    }
    m_readyCallbacks.push_back(std::move(callback));
}

QByteArray DomCaptureManager::exportToBytes(const QString &format)
{
    if (!m_hasDom || m_currentArchivePath.isEmpty() || !m_tempDir || !m_tempDir->isValid()) {
        return {};
    }
    const QString tmpPath = m_tempDir->filePath(u"mem-%1.%2"_s.arg(++m_generation).arg(format));
    if (!exportToFile(tmpPath)) {
        return {};
    }
    QFile f(tmpPath);
    QByteArray bytes;
    if (f.open(QIODevice::ReadOnly)) {
        bytes = f.readAll();
        f.close();
    }
    QFile::remove(tmpPath);
    return bytes;
}

bool DomCaptureManager::exportToFile(const QString &filePath)
{
    if (!m_hasDom || m_currentArchivePath.isEmpty() || !QFileInfo::exists(m_currentArchivePath)) {
        return false;
    }
    const QString bin = archuraBinaryPath();
    if (bin.isEmpty()) {
        return false;
    }

    const QString lower = filePath.toLower();
    QString fmt;
    if (lower.endsWith(u".html"_s) || lower.endsWith(u".htm"_s)) {
        fmt = u"html"_s;
    } else if (lower.endsWith(u".svg"_s)) {
        fmt = u"svg"_s;
    } else if (lower.endsWith(u".archura"_s)) {
        QFile::remove(filePath);
        return QFile::copy(m_currentArchivePath, filePath);
    } else {
        return false;
    }

    QProcess proc;
    proc.start(bin, {u"export"_s, m_currentArchivePath, u"--format"_s, fmt, u"-o"_s, filePath});
    if (!proc.waitForFinished(15000)) {
        proc.kill();
        return false;
    }
    return proc.exitStatus() == QProcess::NormalExit && proc.exitCode() == 0 && QFileInfo::exists(filePath);
}

void DomCaptureManager::saveAsHtml()
{
    saveAsWithFormat(u"html"_s, u"text/html"_s);
}

void DomCaptureManager::saveAsSvg()
{
    saveAsWithFormat(u"svg"_s, u"image/svg+xml"_s);
}

QString DomCaptureManager::defaultExportPath(const QString &format) const
{
    auto *exportMgr = ExportManager::instance();
    QUrl dirUrl = Settings::self()->lastImageSaveAsLocation().adjusted(QUrl::RemoveFilename);
    if (!dirUrl.isValid() || (dirUrl.isLocalFile() && !QDir(dirUrl.toLocalFile()).exists())) {
        dirUrl = QUrl::fromLocalFile(ExportManager::defaultSaveLocation());
    }
    const QString baseDir = dirUrl.toLocalFile();
    QDir().mkpath(baseDir);

    const QString baseName = ExportManager::formattedFilename(
        Settings::imageFilenameTemplate(),
        exportMgr->timestamp(),
        ImageMetaData::windowTitle(exportMgr->image()),
        dirUrl);
    QString candidate = QDir(baseDir).filePath(baseName + u"."_s + format);
    if (QFileInfo::exists(candidate)) {
        for (int i = 1; i < 1000; ++i) {
            const QString numbered = QDir(baseDir).filePath(u"%1-%2.%3"_s.arg(baseName).arg(i).arg(format));
            if (!QFileInfo::exists(numbered)) {
                candidate = numbered;
                break;
            }
        }
    }
    return candidate;
}

void DomCaptureManager::quickHtml()
{
    quickExport(u"html"_s, u"text/html"_s);
}

void DomCaptureManager::quickSvg()
{
    quickExport(u"svg"_s, u"image/svg+xml"_s);
}

void DomCaptureManager::acceptAndExport(const QString &format)
{
    const QString fmt = format.toLower();
    if (fmt != u"svg"_s && fmt != u"html"_s) {
        return;
    }
    m_pendingQuickFormat = fmt;
    Q_EMIT domStateChanged();

    const bool accepted = SelectionEditor::instance()->acceptSelection(ExportManager::NoActions);
    if (!accepted) {
        m_pendingQuickFormat.clear();
        Q_EMIT domStateChanged();
        return;
    }

    const QString mime = fmt == u"svg"_s ? u"image/svg+xml"_s : u"text/html"_s;
    whenReady([this, fmt, mime]() {
        m_pendingQuickFormat.clear();
        quickExport(fmt, mime);
    });
}

void DomCaptureManager::quickExport(const QString &format, const QString &mimeType)
{
    if (m_busy) {
        whenReady([this, format, mimeType]() {
            quickExport(format, mimeType);
        });
        return;
    }
    if (m_exporting) {
        return;
    }
    if (!m_hasDom || m_currentArchivePath.isEmpty() || !QFileInfo::exists(m_currentArchivePath)) {
        InlineMessageModel::instance()->push(
            InlineMessageModel::Warning,
            i18n("No DOM available for this capture — cannot export %1.", format.toUpper()));
        return;
    }
    const QString bin = archuraBinaryPath();
    if (bin.isEmpty()) {
        InlineMessageModel::instance()->push(
            InlineMessageModel::Error,
            i18n("Archura CLI binary not found."));
        return;
    }

    const QString outPath = defaultExportPath(format);
    m_exporting = true;
    Q_EMIT domStateChanged();

    auto *proc = new QProcess(this);
    m_exportProc = proc;

    connect(proc, QOverload<int, QProcess::ExitStatus>::of(&QProcess::finished), this,
            [this, proc, outPath, format, mimeType](int exitCode, QProcess::ExitStatus status) {
                if (m_exportProc == proc) {
                    m_exportProc = nullptr;
                }
                proc->deleteLater();
                m_exporting = false;
                Q_EMIT domStateChanged();

                if (status != QProcess::NormalExit || exitCode != 0 || !QFileInfo::exists(outPath)) {
                    InlineMessageModel::instance()->push(
                        InlineMessageModel::Error,
                        i18n("Could not export %1.", format.toUpper()));
                    return;
                }

                const QUrl fileUrl = QUrl::fromLocalFile(outPath);
                Settings::setLastImageSaveAsLocation(fileUrl);

                // Put file URI + native SVG/HTML MIME payload + path on clipboard so paste works everywhere
                auto *mime = new QMimeData();
                mime->setUrls({fileUrl});
                mime->setText(outPath);
                QFile f(outPath);
                if (f.size() > 0 && f.size() <= 32 * 1024 * 1024 && f.open(QIODevice::ReadOnly)) {
                    mime->setData(mimeType, f.readAll());
                    f.close();
                }
                KSystemClipboard::instance()->setMimeData(mime, QClipboard::Clipboard);

                // Open the exported file directly (skipping the file manager completely!)
                QDesktopServices::openUrl(fileUrl);

                InlineMessageModel::instance()->push(
                    InlineMessageModel::Saved,
                    i18n("Saved, copied & opened %1", QFileInfo(outPath).fileName()),
                    fileUrl);
            });

    proc->start(bin, {u"export"_s, m_currentArchivePath, u"--format"_s, format, u"-o"_s, outPath});
}

void DomCaptureManager::saveAsWithFormat(const QString &format, const QString &mimeType)
{
    if (!m_hasDom || m_currentArchivePath.isEmpty()) {
        return;
    }

    auto *exportMgr = ExportManager::instance();
    QUrl dirUrl = Settings::self()->lastImageSaveAsLocation().adjusted(QUrl::RemoveFilename);
    if (!dirUrl.isValid() || (dirUrl.isLocalFile() && !QDir(dirUrl.toLocalFile()).exists())) {
        dirUrl = QUrl::fromLocalFile(ExportManager::defaultSaveLocation());
    }

    const QString baseName = ExportManager::formattedFilename(
        Settings::imageFilenameTemplate(),
        exportMgr->timestamp(),
        ImageMetaData::windowTitle(exportMgr->image()),
        dirUrl);
    const QString suggested = baseName + u"."_s + format;

    auto *dialog = new QFileDialog();
    dialog->setAcceptMode(QFileDialog::AcceptSave);
    dialog->setFileMode(QFileDialog::AnyFile);
    dialog->setDirectoryUrl(dirUrl);
    dialog->selectFile(suggested);
    dialog->setDefaultSuffix(u"."_s + format);
    dialog->setMimeTypeFilters({mimeType});

    connect(dialog, &QFileDialog::finished, this, [this, dialog, format](int result) {
        dialog->deleteLater();
        if (result != QDialog::Accepted) {
            return;
        }
        const QUrl chosen = dialog->selectedUrls().value(0);
        if (!chosen.isLocalFile()) {
            return;
        }
        QString outPath = chosen.toLocalFile();
        if (!outPath.toLower().endsWith(u"."_s + format)) {
            outPath += u"."_s + format;
        }
        if (exportToFile(outPath)) {
            Settings::setLastImageSaveAsLocation(QUrl::fromLocalFile(outPath));
            InlineMessageModel::instance()->push(
                InlineMessageModel::Saved,
                i18n("Saved as %1", QFileInfo(outPath).fileName()));
        } else {
            InlineMessageModel::instance()->push(
                InlineMessageModel::Error,
                i18n("Could not export %1.", format.toUpper()));
        }
    });
    dialog->open();
}

void DomCaptureManager::copyHtml()
{
    if (!m_hasDom || m_currentArchivePath.isEmpty() || !m_tempDir || !m_tempDir->isValid()) {
        return;
    }
    const QString tmpHtml = m_tempDir->filePath(u"clip-%1.html"_s.arg(m_generation));
    if (!exportToFile(tmpHtml)) {
        InlineMessageModel::instance()->push(InlineMessageModel::Error, i18n("Could not copy HTML."));
        return;
    }
    QFile f(tmpHtml);
    if (!f.open(QIODevice::ReadOnly)) {
        return;
    }
    const QByteArray bytes = f.readAll();
    f.close();
    QFile::remove(tmpHtml);

    auto *mime = new QMimeData();
    mime->setData(u"text/html"_s, bytes);
    mime->setText(QString::fromUtf8(bytes));
    KSystemClipboard::instance()->setMimeData(mime, QClipboard::Clipboard);

    InlineMessageModel::instance()->push(InlineMessageModel::Copied, i18n("Copied HTML to clipboard."));
}

void DomCaptureManager::upscale2x()
{
    if (m_upscaling || !m_tempDir || !m_tempDir->isValid()) {
        return;
    }
    const QString bin = archuraBinaryPath();
    if (bin.isEmpty()) {
        return;
    }

    SpectacleCore::instance()->syncExportImage();
    const QImage current = ExportManager::instance()->image();
    if (current.isNull()) {
        return;
    }

    const QString inPath = m_tempDir->filePath(u"up-in-%1.png"_s.arg(++m_generation));
    const QString outPath = m_tempDir->filePath(u"up-out-%1.png"_s.arg(m_generation));
    if (!current.save(inPath, "PNG")) {
        return;
    }

    m_upscaling = true;
    Q_EMIT domStateChanged();

    auto *proc = new QProcess(this);
    m_upscaleProc = proc;

    connect(proc, QOverload<int, QProcess::ExitStatus>::of(&QProcess::finished), this,
            [this, proc, inPath, outPath](int exitCode, QProcess::ExitStatus status) {
                QFile::remove(inPath);
                if (m_upscaleProc == proc) {
                    m_upscaleProc = nullptr;
                }
                proc->deleteLater();
                m_upscaling = false;
                Q_EMIT domStateChanged();

                if (status == QProcess::NormalExit && exitCode == 0 && QFileInfo::exists(outPath)) {
                    QImage upscaled(outPath);
                    QFile::remove(outPath);
                    if (!upscaled.isNull()) {
                        SpectacleCore::instance()->applyUpscaledImage(upscaled);
                        InlineMessageModel::instance()->push(
                            InlineMessageModel::InformationalType,
                            i18n("Upscaled to %1 × %2", upscaled.width(), upscaled.height()));
                        return;
                    }
                }
                QFile::remove(outPath);
                InlineMessageModel::instance()->push(
                    InlineMessageModel::Error,
                    i18n("Could not upscale screenshot."));
            });

    proc->start(bin, {u"upscale-image"_s, inPath, outPath, u"--factor"_s, u"2"_s});
}

#include "moc_DomCaptureManager.cpp"
