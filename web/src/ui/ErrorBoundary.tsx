import { Component, type ReactNode } from 'react'
import { AlertTriangle, RotateCw } from 'lucide-react'

/** Keeps one broken page from blanking the whole console: shows the error and a retry instead. */
export class PageErrorBoundary extends Component<{ resetKey: string; children: ReactNode }, { error: Error | null; key: string }> {
  state = { error: null as Error | null, key: this.props.resetKey }

  static getDerivedStateFromError(error: Error) {
    return { error }
  }

  static getDerivedStateFromProps(props: { resetKey: string }, state: { error: Error | null; key: string }) {
    // Navigating to another page clears the error.
    return props.resetKey !== state.key ? { error: null, key: props.resetKey } : null
  }

  componentDidCatch(error: Error) {
    console.error('[page crash]', error)
  }

  render() {
    if (!this.state.error) return this.props.children
    return (
      <div className="card mx-auto mt-10 max-w-lg p-6 text-center">
        <AlertTriangle className="mx-auto h-8 w-8 text-warn" />
        <h2 className="mt-3 text-[17px] font-semibold">这个页面出错了</h2>
        <p className="mono mt-2 break-all text-[12px] text-ink-3">{this.state.error.message}</p>
        <button className="btn mt-4" onClick={() => this.setState({ error: null })}>
          <RotateCw /> 重试
        </button>
      </div>
    )
  }
}
