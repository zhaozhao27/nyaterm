# Windows FFmpeg library

The standalone `avcodec-62.dll` exceeds GitHub's 100 MiB file limit. Its
ZIP contains the original DLL. To extract it next to the archive, run this
command in PowerShell from the repository root.

```powershell
Expand-Archive -LiteralPath vendor/cooker/android/windows/avcodec-62.dll.zip -DestinationPath vendor/cooker/android/windows
```

The extracted file has this SHA-256 digest.

```text
cd3078253d6150e1a391f6aac8825e50d4815a91fd04076a8cd7103736539319
```
