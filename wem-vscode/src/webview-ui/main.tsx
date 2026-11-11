import { createRoot } from 'react-dom/client'
import '@vscode/codicons/dist/codicon.css'
import './index.css'
import { ChatApp } from './ChatApp'

const root = document.getElementById('root')
if (root) createRoot(root).render(<ChatApp />)
