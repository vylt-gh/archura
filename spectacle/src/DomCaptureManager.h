/* SPDX-FileCopyrightText: 2026 Archura Contributors
 * SPDX-License-Identifier: LGPL-2.0-or-later
 */

#pragma once

#include <QImage>
#include <QObject>
#include <QProcess>
#include <QQmlEngine>
#include <QRectF>
#include <QString>
#include <QTemporaryDir>
#include <functional>
#include <memory>
#include <vector>

class DomCaptureManager : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_SINGLETON

    Q_PROPERTY(bool hasDom READ hasDom NOTIFY domStateChanged FINAL)
    Q_PROPERTY(bool busy READ busy NOTIFY domStateChanged FINAL)
    Q_PROPERTY(bool upscaling READ upscaling NOTIFY domStateChanged FINAL)
    Q_PROPERTY(bool exporting READ exporting NOTIFY domStateChanged FINAL)

public:
    static DomCaptureManager *instance();

    static DomCaptureManager *create(QQmlEngine *engine, QJSEngine *)
    {
        auto inst = instance();
        Q_ASSERT(inst);
        Q_ASSERT(inst->thread() == engine->thread());
        QJSEngine::setObjectOwnership(inst, QJSEngine::CppOwnership);
        return inst;
    }

    bool hasDom() const { return m_hasDom; }
    bool busy() const { return m_busy; }
    bool upscaling() const { return m_upscaling; }
    bool exporting() const { return m_exporting; }
    bool hasPendingQuickExport() const { return !m_pendingQuickFormat.isEmpty(); }

    /// Triggers async structured capture for an active/picked window screenshot.
    void captureForImage(const QImage &image, const QString &windowTitle, bool isFullScreen);

    /// Triggers async structured capture cropped to an exact screen-space rectangular region.
    void captureForRegion(const QRectF &screenRect, const QImage &croppedImage);

    /// Synchronously exports the current capture to `.html` or `.svg` (used by ExportManager::save).
    bool exportToFile(const QString &filePath);

    /// Exports current capture to HTML or SVG bytes in memory (used by ExportManager CopyImage).
    QByteArray exportToBytes(const QString &format);

    /// Invokes `callback` immediately if idle, or as soon as the in-flight capture finishes.
    void whenReady(std::function<void()> callback);

    Q_INVOKABLE void saveAsHtml();
    Q_INVOKABLE void saveAsSvg();
    Q_INVOKABLE void quickHtml();
    Q_INVOKABLE void quickSvg();
    Q_INVOKABLE void acceptAndExport(const QString &format);
    Q_INVOKABLE void copyHtml();
    Q_INVOKABLE void upscale2x();

Q_SIGNALS:
    void domStateChanged();

private:
    explicit DomCaptureManager(QObject *parent = nullptr);
    ~DomCaptureManager() override;

    QString archuraBinaryPath() const;
    QString defaultExportPath(const QString &format) const;
    void startCaptureProcess(const QStringList &args, const QString &archivePath, const QString &pixelsPath);
    void quickExport(const QString &format, const QString &mimeType);
    void saveAsWithFormat(const QString &format, const QString &mimeType);

    std::unique_ptr<QTemporaryDir> m_tempDir;
    QProcess *m_captureProc = nullptr;
    QProcess *m_exportProc = nullptr;
    QProcess *m_upscaleProc = nullptr;
    QString m_currentArchivePath;
    QString m_pendingQuickFormat;
    bool m_hasDom = false;
    bool m_busy = false;
    bool m_upscaling = false;
    bool m_exporting = false;
    quint64 m_generation = 0;
    std::vector<std::function<void()>> m_readyCallbacks;
};
