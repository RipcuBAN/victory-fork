# Lanza el juego con victory-fork (github.com/fxceless/victory-fork, GPL-3.0) en vez de xcl.
# Según su README pinta el mundo (cinemática y prólogo iluminados) a 2-4 fps; probado por ellos en Windows 11.
# Teclado como mando si no hay mando: WASD/IJKL sticks, Enter=A, Backspace=B, Esc=Menu, F1=Menú Ajustes Victory, F2=Ratón, F3=Panel FPS.
$root = $PSScriptRoot
if (Get-Process xcl, victory, game_scarlett_master -ErrorAction SilentlyContinue) {
    Write-Host 'Ya hay una copia del juego abierta (xcl o victory). Ciérrala y vuelve a lanzar.'; exit 1
}
$exe = "$root\victory-fork\target\release\victory.exe"
if ($args -contains '-diag') { $exe = "$root\victory-fork\target\diag\victory.exe" }  # binario con capturas (VICTORY_SHOT)
# Modos de prueba A/B para el TDR del 29-11. No cambian el juego normal:
#  -check    compara cada draw de una ventana con un clamp nuevo (VICTORY_INDIRECT_WINDOW_CHECK=1)
#  -nowindow apaga las ventanas de draws indirectos desde el inicio, para ver si el TDR viene de ahí
$checkWindows = $args -contains '-check'
$noWindows = $args -contains '-nowindow'
$debugCommand = $args -contains '-debug'
# -sharp: perfil Series X (el "Sharp" de ProjectNeptuneVI): el juego pinta a 1920x1080 en vez de 1280x720.
# Antes costaba fps (8,1 Series S vs 5,5-6,8 Series X el 26-11), pero hoy el GPU espera 0-3,7 ms por frame,
# asi que el limite es la CPU y deberia salir casi gratis. -fast fuerza Series S.
$sharp = ($args -contains '-sharp') -and -not ($args -contains '-fast')
if ($checkWindows) { $env:VICTORY_INDIRECT_WINDOW_CHECK = '1' }
if ($noWindows) { $env:VICTORY_INDIRECT_WINDOW = '0' }
# -debug usa el binario de diagnóstico. NO activa VICTORY_D3D12_DEBUG=1:
# en este PC el debug layer exige una configuración de SDK de D3D12 que el exe
# no tiene (0x887E0003) y el juego muere antes del primer frame. Si se configura
# Agility SDK, se puede poner a mano antes de lanzar.
if ($debugCommand) {
    $exe = "$root\victory-fork\target\diag\victory.exe"
    $env:VICTORY_ASYNC_PRESENT = '0'
}
$env:VICTORY_CONFIG = "$root\victory-fork\victory.toml"
$env:VICTORY_MENU_FILE = "$root\victory-settings.txt"
# su README: 240-350 ms por frame con el relay frente a 420-450 ms sin él
$env:VICTORY_RELAY = '2'
# copias de los buffers del juego en la VRAM (12 GB) y comparaciones en paralelo: su README, 240-350 ms/frame
$env:VICTORY_WIDE_BACK = '1'
$env:VICTORY_CARD_BUFFERS_MIN_MB = '1'
$env:VICTORY_CARD_BUFFERS_MB = '1280'
# del fork (25-11 noche), medidos y comprobados exactos (misma imagen): 104 -> 97 ms/frame en su 4070
$env:VICTORY_CARD_BUFFERS_MIN_KB = '64'      # copias pequeñas también en VRAM: -18 ms de GPU por frame
$env:VICTORY_INDIRECT_GATHER = '1'           # registros indirectos sueltos en una sola pasada (7,9 M comprobados, 0 distintos)
$env:VICTORY_CARD_REHASH_RUNS = '1'
$env:VICTORY_JOIN_PARTS = '1'                # mismas listas, mismo orden, menos envíos (~6 %)
$env:VICTORY_BACK_OWN_VIEW = '1'
# objetivo >10 fps en la 3060: cargas de buffer de 4 en 4 (bit 64) + fast-math seguro (bit 128 con FAST_BITS=24: sin NaN/Inf roto)
$env:VICTORY_SHADER_OPT = '255'
$env:VICTORY_SHADER_FAST_BITS = '24'
# ICONIC-GDK-NVIDIA: de 500 ms a 80 ms de espera por frame por pipelines que aún se están creando.
# Evita los parones de segundos al entrar en zonas nuevas; lo que no llega a tiempo se deja fuera
# y se recoge del caché en el siguiente frame. Nuestro fork no tiene VICTORY_SCREEN_WAIT_MS.
$env:VICTORY_PIPELINE_WAIT_MS = '80'
# medido en esta RTX 3060: subir texturas se comía 237 ms de cada frame; con 50 ms el frame en la
# cinemática pasa de 340-500 ms a 190-240 ms (las texturas llegan nítidas a lo largo de más frames)
$env:VICTORY_TEXTURE_STAGE_MS = '12'   # 27-11: tope 12 ms/frame de subida para evitar tirones durante streaming (con GPU detile sigue subiendo rápido)
# del fork (25-11): envío en hilo propio, copias de vuelta en cola de copia, texturas sin esperar; la imagen no cambia
$env:VICTORY_ASYNC_SUBMIT = '1'
$env:VICTORY_QUEUE2 = '1'
$env:VICTORY_TEXTURE_NO_WAIT = '1'
# en el mundo la GPU es el límite (165-170 de 280 ms/frame, log 25-11 15:37): ventanas de draws indirectos en vez
# de un clamp por registro (su README: 145->124 ms a 4500 draws, 271->211 a 10000); misma imagen. Se apagan
# solas al primer error del driver en el registro de eventos (drvwatch, activo por defecto).
$env:VICTORY_INDIRECT_WINDOW = '1'
$env:VICTORY_COPY_PLAIN = '1'
# programas de ondas de 64 que la NVIDIA rechaza (LDS en una rama): 2 ondas de 32 sin barrera (aproximado,
# no puede colgar); sin esto esas pasadas no se ejecutan. Cambiarlo invalida la caché de shaders.
$env:VICTORY_ASYNC_PRESENT = '1'   # el present del juego no espera a que preparemos el frame (perfil: 193 ms/frame de espera); quitar si da tirones o fallos
if ($args -contains '-diag') { $env:VICTORY_ASYNC_PRESENT = '0' }  # 28-11: las capturas (VICTORY_SHOT) quieren el frame entero
# $env:VICTORY_WAVE_RACY_LDS = '1'   # QUITADO: medido 25-11, la iluminación y los meshes salen peor
# del fork (26-11), medidos por ellos (8,2-8,6 fps en su 4070). Probados aquí 26-11 uno a uno: todos llegan
# al mundo (mediana 172-178 ms frente a 191 sin ellos) menos LOOKUP_CACHE, que agota la RAM cargando el mundo.
$env:VICTORY_TEXTURE_BACK = '1'        # el agua bien: barcos que flotan, superficie iluminada
$env:VICTORY_HEAP_WORKER = '1'         # texturas por índice en un hilo propio (+40 % frames en el barco)
$env:VICTORY_PARALLEL_REFRESH = '1'    # comprobaciones de texturas en paralelo (-9 ms/frame)
$env:VICTORY_SETTLE_ROOM = '1'         # más margen a los envíos antes de asentarlos (-11 ms/frame)
# $env:VICTORY_LOOKUP_CACHE = '1'        # NO: agota la RAM en este PC (2 de 2 pruebas cortadas cargando)
$env:VICTORY_LEVELS_ON_DEMAND = '1'
$env:VICTORY_MERGE_GAP = '64'
$env:VICTORY_MERGE_RUNS = '4096'
$env:VICTORY_STAGING_POOL = '1'
$env:VICTORY_STAGING_POOL_MB = '256'
# 27-11, medido en Series S en esta RTX 3060 (12 GB VRAM): con 1024 MB se quedaba sin sitio (8000+ avisos) y
# trituraba texturas; con VICTORY_GPU_DETILE=1 subir 80 MB solo cuesta ~3 ms de CPU, así que subimos budget y stage.
$env:VICTORY_TEXTURE_BUDGET_MB = '3072'    # tope de copias de texturas en la VRAM (3 GB de 12 GB, 0 thrashing)
$env:VICTORY_TEXTURE_STAGE_MB = '24'       # subida de texturas por frame (evita picos de 200-700 ms al cargar zonas)
$env:VICTORY_LEVELS_MIN_KB = '256'
$env:VICTORY_HEAP_LOCKS = '1'              # menos esperas en los bloqueos del heap
$env:VICTORY_TABLE_STAGES = '1'            # las etapas de un draw comparten tablas
$env:VICTORY_LIST_REUSE = '1'
$env:VICTORY_HEAP_PASS_MARKED = '1'        # la pasada del heap solo mira lo marcado
$env:VICTORY_HEAP_PASS_ASIDE = '1'         # 29-11: la pasada de heap_buffers corre en su propio hilo fuera de grabación (-12 a -17 ms CPU)
$env:VICTORY_WC_NO_BACK = '1'              # 29-11: los buffers write-combined grandes (>= 1 MB) dejan escrituras de shader en VRAM (-6 a -10 ms CPU)
$env:VICTORY_WC_NO_BACK_MIN_KB = '1024'    # protege readbacks pequeños (< 1 MB) como auto-exposición para mantener imagen exacta
$env:VICTORY_HELPER_PRIORITY = '1'         # prioridad ABOVE_NORMAL en hilos submit/relay/aside en CPUs de 6 núcleos
$env:VICTORY_FPS_COUNTER = '1'             # panel de telemetría/FPS arriba a la izquierda (F3 alterna modo, F1 abre menú ajustes)
$env:VICTORY_PLANES = '1'                  # compositor de 2 planos Series S (escena + interfaz/HUD/menús)
# 26-11: nuestro trabajo en la gráfica era ~35 ms/frame (envío+hash 27,7, comparaciones 7). Upstream midió con
# CARD_BUFFERS_MIN_KB=64: SYNC_BATCH 24-28 -> 5,3-5,7 ms; HASH_LEN hashea solo los bytes del buffer (y el agua sale bien).
$env:VICTORY_CARD_SYNC_BATCH = '1'
$env:VICTORY_CARD_HASH_LEN = '1'
# 26-11, de trustno1-coder/VIctory-NVIDIA (21,8 fps en una RTX 5070): parches al ejecutable 1.0.2.1 portados a esta rama.
# 28-11 (medido): RENDER_SCALE=0.5 con la ruta FidelityFX dejaba la escena NEGRA por el parche "FSR maximum";
# con VICTORY_FSR_MAX_PATCH=0 solo se aplica la escala: imagen correcta, bahía 15-16 fps reales (antes 14-15).
$env:VICTORY_RENDER_SCALE = '0.5'
$env:VICTORY_FSR_MAX_PATCH = '0'
# 28-11 (medido): el volumen 128x128x8 que se copia por alias (R32_UINT -> R9G9B9E5) llega con datos malos:
# nubes arcoíris y bloques oscuros en el agua. Sin copiarlo las nubes salen blancas y bien.
$env:VICTORY_ALIAS_SKIP = '128x128x8'
# 29-11 (medido): el recorte HDR del traductor (por defecto activo) convierte NaN en 65024 y posteriza
# cielo y agua (imagen quemada a bandas). Apagado: imagen normal y bahía 16-18 fps reales (31-35 con FG).
$env:VICTORY_HDR_CLAMP = '0'
$env:VICTORY_OWN_UPSCALER = '0'       # ruta FidelityFX: la única que da depth/motion vectors a FSR 3 Frame Gen (con 1 el juego no llama a FSR y FG no arranca)
$env:VICTORY_FSR_FRAMEGEN = '1'       # 28-11 medido: Series S 1280x720 nativo, 17 fps reales -> 35 en pantalla (FG x2), imagen correcta
# 29-11 (medido): sin esto el juego renderiza a 960x540 y FSR lo estira a 1920x1080 -> imagen borrosa.
# El GPU solo espera 9.4 ms de un frame de 89.5 (vamos sobrados de GPU, el limite es la CPU), asi que
# subir la resolucion interna cuesta casi lo mismo en fps. 0.75 = 1440x810 es el maximo que admite el
# build (sus constantes FSR son 0.5, 0.4, 1/3, 0.75); 1.0 (nativo) revienta el juego en su ruta de error
# fatal (+0x2219650, 0x80000003), probado hoy.
# En Series X (-sharp) NO se toca la escala: el juego elige la suya y con el lever a 1.0 se mata en
# su ruta de error fatal (+0x2219650, 0x80000003, probado hoy).
if (-not $sharp) {
    $env:VICTORY_RENDER_SCALE = '1.0'  # 0.5 = 960x540 (por defecto del juego), 1.0 = sube el suelo del upscaler propio y FSR se queda en 2/3 = 1280x720 (maximo estable; 0.75 y nativo revientan el juego, probado hoy)
}
$env:VICTORY_WC_NO_BACK = '1'         # 29-11: no releer buffers write-combined >= 1 MiB cada frame (7.4 ms de "copying back" por frame; conmutables en vivo en el menu F1)
$env:VICTORY_FIDELITYFX_DIR = "$root\victory-fork\target\release\fidelityfx"
$env:VICTORY_BVH_MISS = '1'           # los rayos terminan en la raíz: -10 ms, algo menos de luz rebotada
$env:VICTORY_PORT_DESCRIPTORS = '1'   # 26-11, de avatarmanz: el juego marca los slots que escribe (93-96 -> 85 ms)
$env:VICTORY_KBM_GTA = '1'            # 26-11, de Belobug: teclado y ratón como GTA V PC (F2 o ~ bloquea el ratón para mirar)
$env:VICTORY_WAVE_WIDE = 'last'       # 27-11: ramas de onda entera solo donde si no la 3060 rechaza el compute (22 de 29 pasan a 32 lanes)
$env:VICTORY_TABLED_ALL = '1'          # 27-11, fxceless PR #1414: mediana 120 -> 102 ms, fotograma habitual 119 -> 80 ms
# 27-11, merge origin/main + cherry-picks nvidia/main:
# Ya activos por defecto en el binario: VICTORY_MASKED_PATCH (-10 a -15 ms), VICTORY_MESH_LAUNCH (-5 ms GPU),
# VICTORY_CARD_HASH_WIDE (-28 ms GPU), VICTORY_SEGMENTS_ACROSS (-3 ms), VICTORY_LDS_INIT_HOIST, VICTORY_LDS_FLAGS,
# VICTORY_RAW_VIEW_CLAMP (nvidia #24), VICTORY_THREAD_TICKET (nvidia #30, fix grupos 2D 16x2 en NVIDIA).
$env:VICTORY_BVH_BUILDER = '0'         # mantener BVH builder apagado para rendimiento (encendido baja a 0.2-3 fps y puede crashear)
$env:VICTORY_DENY_PIPELINES_FILE = "$root\victory-fork\diagnostics\deny-raytracing-resolve.txt" # salta los 1000 CS_RaytracingResolve (3-6s c/u + TDRs)
$env:VICTORY_WAVE_PAIRS_ONLY = '5dc3b25986622949,6f225b641c5b0708' # agua en paired wave64 (color verde correcto en NVIDIA 32-lane)
$env:VICTORY_WAVE_PAIRS_FP32 = 'non-ieee-rne-ftz'                  # reducciones FP32 ordenadas para los 2 shaders de agua
$env:VICTORY_GPU_DETILE = '1'          # detile de texturas en GPU mediante compute shader en preludio (0.00 ms detile CPU)
$env:VICTORY_CARD_COPY = '1'           # 27-11: copias de buffers escritos por shaders hechas en GPU (elimina ~27 ms/frame de settles)
# $env:VICTORY_INPLACE_CONSTANTS = '1' # 0 regiones abiertas en Win10/xmem en prueba 27-11; dejar apagado
$env:VICTORY_PATCH_LEAN = '1'          # parcheo de páginas sucio más ligero bajo escrituras de shader
$env:VICTORY_SPREAD_LEAN = '1'         # dispatches <= 65535 grupos por firma simple
$env:VICTORY_WAVE_LOCAL_FIRST = '1'    # wave64 compute sin LDS en modo local desde el inicio (menos barreras en 3060)
$env:VICTORY_SKIP_BINK = '1'           # 27-11, nvidia #26: salta vídeos Bink de arranque (poner a 0 para ver intros)
# 27-11, 13 switches exactos verificados en mundo vivo en esta RTX 3060 (0 crashes, 0 TDRs, 6.4-7.6 -> 13.0-14.3 fps):
$env:VICTORY_LIGHT_REFRESH = '1'       # refresco ligero de copias host usando bits de bloque
$env:VICTORY_NEAR_WRITES = '1'         # escrituras cercanas en el seguimiento de páginas
$env:VICTORY_REFRESH_ONCE = '1'        # no refrescar dos veces el mismo rango en una misma submission
$env:VICTORY_HEAP_SYNC_CUT = '1'       # recorta el barrido de sincronización del heap (fix underflow con PORT_DESCRIPTORS)
$env:VICTORY_SYNC_BESIDE = '1'         # sincronización del view heap en paralelo a la preparación
$env:VICTORY_RETIRE_LEAN = '1'         # libera referencias repetidas de slots al instante
$env:VICTORY_VIEW_KNOWN = '1'          # evita consultas redundantes en memoria de vistas ya conocida
$env:VICTORY_ABSENT_ONCE = '1'         # consulta única para páginas ausentes
$env:VICTORY_DIRTY_4K = '1'            # seguimiento fino de páginas sucias a 4 KiB
$env:VICTORY_COPY_CHANGED = '1'        # copia solo rangos realmente modificados
$env:VICTORY_CARD_CHANGED_LIST = '1'   # lista compacta de piezas cambiadas en VRAM
$env:VICTORY_WIDE_MERGE = '1'          # fusión en paralelo de escrituras de shader
$env:VICTORY_WINDOW_JUMP = '1'         # salto rápido de ventanas en draws indirectos
# Desactivados a propósito en esta RTX 3060 (medidos 27-11):
# - VICTORY_REAPER=1: el hilo único de borrado se atrasa y llena la VRAM a 10.84/10.93 GB (stalls de 178 ms)
# - VICTORY_CARD_FILLS=1: añade ~2122 pares copy+barrier/frame en la cola 3D (empeora frame time)
# - VICTORY_CARD_FETCH_INFLIGHT=1: anula VICTORY_QUEUE2=1 y satura la GPU al 96% (baja a 1.8-2.6 fps)
# - VICTORY_WIDE_REFRESH=1: contención de bloqueos en copias cortas (copies 27.4 -> 34.4 ms)
# - VICTORY_QUEUE2=3: añade +0.8 ms CPU en card_before (mantener VICTORY_QUEUE2=1)
$env:VICTORY_PIPELINE_PIECES = '0'   # 29-11: con 1 salen triángulos negros (reloj de arena) en el agua; con 0 mismos fps
# antes:                    # 28-11: verificado en vivo (0 crashes, 0 TDRs, +5200 pipelines 0x1c8 con blend/SampleCoverage/dynamic2)
$env:VICTORY_PIPELINE_PIECES_ONLY = 'graphics'
$env:VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED = '1'
# Aplica ajustes guardados desde el menú F1 dentro del juego (si existen):
if (Test-Path $env:VICTORY_MENU_FILE) {
    Get-Content $env:VICTORY_MENU_FILE | ForEach-Object {
        $line = $_.Trim()
        if ($line -and -not $line.StartsWith('#') -and $line.Contains('=')) {
            $kv = $line.Split('=', 2)
            $k = $kv[0].Trim()
            $v = $kv[1].Trim()
            if ($k.StartsWith('VICTORY_')) {
                Set-Item -Path "Env:$k" -Value $v
            }
        }
    }
}
if ($args -contains '-diag') { $env:VICTORY_ASYNC_PRESENT = '0' }  # mantener capturas completas en modo -diag
New-Item -ItemType Directory -Force "$root\victory-data" | Out-Null
# 28-11: captura de un frame (archivo "take" en esa carpeta -> events.txt + snap-*.png). SOLO funciona con el binario diag
# (cargo build --profile diag -p victory --features diagnostics); en release no hace nada.
$env:VICTORY_SHOT = "$root\victory-data\shots"
New-Item -ItemType Directory -Force $env:VICTORY_SHOT | Out-Null
if ($debugCommand) { $log = "$root\ultimo_victory_debug.log" }
elseif ($sharp) { $log = "$root\ultimo_victory_sharp.log" }
elseif ($noWindows) { $log = "$root\ultimo_victory_nowindow.log" }
elseif ($checkWindows) { $log = "$root\ultimo_victory_check.log" }
else { $log = "$root\ultimo_victory.log" }
# Series S: el juego pinta a 1280x720 y nuestro escalado lo sube a 1080p (medido 26-11: 8,1 fps frente a 5,5-6,8
# como Series X; pelo con bordes pixelados). Con -sharp no se pasa "--console series-s": Series X, más nítido.
# Redirección nativa por cmd.exe (sin Tee-Object de PowerShell 5.1, que envolvía cada línea stderr en ErrorRecord y restaba ~2-3 fps):
$consoleArg = if ($sharp) { '' } else { '--console series-s' }
Write-Host "Lanzando VIctory ($(if ($sharp) { 'Series X / Sharp' } else { 'Series S' }), AMD FSR 3 Frame Gen x2 + Two-Plane HUD + Menú F1 + 0x1c8 Graphics + WC_NO_BACK + HEAP_ASIDE)..."
Write-Host "Log en vivo: $log  (crashes.log en $root\victory-data\data)"
cmd /c """$exe"" run ""$root\game_scarlett_master.exe"" --execute $consoleArg > ""$log"" 2>&1"
Write-Host "Cerrado. Log: $log"



