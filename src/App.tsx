/**
 * @license
 * SPDX-License-Identifier: Apache-2.0
 */
import { getWebGreeting } from './greeting';

/**
 * Punto de entrada web mínimo ("Hello World") solicitado para que el entorno web
 * compile y arranque limpiamente, mientras el emulador móvil completo reside en
 * /rust-core y /android.
 */
export default function App() {
  return (
    <main className="min-h-screen w-full bg-slate-950 text-slate-100 flex items-center justify-center p-6">
      <h1 className="text-4xl font-bold tracking-tight">{getWebGreeting()}</h1>
    </main>
  );
}
