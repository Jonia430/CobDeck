import React from 'react';
import { createRoot } from 'react-dom/client';
import App from './App';
import { consumeTokenFromUrl } from './lib/api';
import './styles.css';

consumeTokenFromUrl();

const container = document.getElementById('root');
if (!container) throw new Error('root container missing');

createRoot(container).render(<App />);
