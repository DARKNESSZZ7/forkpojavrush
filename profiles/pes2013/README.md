# Port do PES 2013 (PSP) para Android

Estado: só a base. O jogo ainda não roda e não há APK.

Base: PSPRecomp (licença MIT), https://github.com/jessicanataliagta/PSPRecomp
(o perfil do GTA VCS não foi incluído).

## Próximos passos
1. No PPSSPP, salvar o EBOOT.BIN descriptografado do seu PES 2013.
2. Colocar em `profiles/pes2013/game/EBOOT.BIN` (ignorado pelo git).
3. Analisar com `psp_analyze` e gerar o C++ com `psp_recomp`.
4. Implementar sistema, vídeo, áudio e controles; depois o APK.

Não envie para este repositório: ISO, EBOOT, assets ou código gerado do jogo.

## Compilar a base
    cmake -S . -B out -DPSPRECOMP_PROFILE=""
    cmake --build out
