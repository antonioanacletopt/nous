@echo off
rem Nous - a casa (P6): arranca o daemon so se ainda nao estiver
rem ativo na porta do config (idempotente, para o shell:startup)
rem Nota: o daemon e lancado DIRECTO daqui (start /B), nunca via
rem Start-Process -ArgumentList: os espacos no caminho ("AI - Studies")
rem partem os argumentos.
powershell -NoProfile -Command "try { $null = Invoke-WebRequest -UseBasicParsing -TimeoutSec 3 http://localhost:8642/health; exit 0 } catch {}"
if %errorlevel%==0 exit /b 0
start "" /B "C:\Users\voce\source\AI - Studies\nous\target\release\nous.exe" --config "C:\Users\voce\source\AI - Studies\nous\config.toml" daemon > "C:\Users\voce\source\AI - Studies\nous\data\daemon-out.log" 2> "C:\Users\voce\source\AI - Studies\nous\data\daemon-err.log"
